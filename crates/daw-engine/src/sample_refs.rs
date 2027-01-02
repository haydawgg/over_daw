//! Sample references for the built-in Sampler and Drum Rack (Architecture
//! plan, Phase 4).
//!
//! The plug-ins keep receiving inline PCM in their `ODX1` extra section —
//! they are unchanged and still work standalone in other hosts. The
//! *project*, however, stores a compact **reference form**: the file path
//! and frame window of each sample instead of up to 32 MB of PCM, so
//! project JSON, recovery snapshots, render jobs and every undo step stay
//! small. The host converts between the two:
//!
//! - [`expand_sample_refs`] before a state is loaded into a plug-in
//!   (mount, in-place state load, offline render);
//! - [`compact_saved_state`] after a state is read back from a plug-in, by
//!   re-attaching the reference extra the host last loaded. Built-in
//!   samplers never change their extra section on their own (samples are
//!   only ever loaded by the host), so the plug-in's PCM always equals the
//!   expansion of that reference.
//!
//! Inline PCM blobs (older projects, presets) stay valid and load as before.
//!
//! Reference extras:
//! - Sampler: `ODSR` + version (u8) + [`SampleRef`] + optional `ODSL`
//!   slice table (same layout as after an `ODS1` payload).
//! - Drum Rack: the `ODDR` rack with every referenced pad's PCM removed,
//!   followed by `ODPR` + count (u8) + `pad (u8)` + [`SampleRef`] entries.

use std::path::Path;
use std::sync::Arc;

use daw_core::DecodedAudio;

/// Magic of a sampler reference extra.
pub const SAMPLER_REF_MAGIC: &[u8; 4] = b"ODSR";
/// Magic of the drum rack pad-reference table.
pub const PAD_REF_MAGIC: &[u8; 4] = b"ODPR";
const REF_VERSION: u8 = 1;

/// One referenced sample: a frame window of an audio file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRef {
    pub path: String,
    /// First source frame of the window.
    pub start_frame: u32,
    /// Window length in frames; `0` = to the end of the file.
    pub frames: u32,
}

/// Edits one reference and returns whether it changed. The flag says that the
/// reference is a drum pad playing its whole file.
type RefEdit<'a> = dyn FnMut(&mut SampleRef, bool) -> bool + 'a;

impl SampleRef {
    /// The whole file.
    #[must_use]
    pub fn whole(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            start_frame: 0,
            frames: 0,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let path = self.path.as_bytes();
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
        out.extend_from_slice(&self.start_frame.to_le_bytes());
        out.extend_from_slice(&self.frames.to_le_bytes());
    }

    fn decode(data: &[u8], pos: &mut usize) -> Option<Self> {
        let len = read_u32(data, pos)? as usize;
        if len > 64 * 1024 {
            return None;
        }
        let path = std::str::from_utf8(data.get(*pos..pos.checked_add(len)?)?)
            .ok()?
            .to_owned();
        *pos += len;
        let start_frame = read_u32(data, pos)?;
        let frames = read_u32(data, pos)?;
        Some(Self {
            path,
            start_frame,
            frames,
        })
    }

    /// Whether the window begins after the last of `file_frames` frames, so
    /// nothing of it can sound.
    fn starts_past(&self, file_frames: usize) -> bool {
        self.start_frame > 0 && self.start_frame as usize >= file_frames
    }

    /// Whether a fixed window ends after the last of `file_frames` frames.
    fn is_cut_by(&self, file_frames: usize) -> bool {
        self.frames > 0
            && (self.start_frame as usize).saturating_add(self.frames as usize) > file_frames
    }

    /// The referenced window of `audio` as `(rate, left, right)`.
    fn window<'a>(&self, audio: &'a DecodedAudio) -> (u32, &'a [f32], &'a [f32]) {
        let total = audio.frame_count();
        let start = (self.start_frame as usize).min(total);
        let end = if self.frames == 0 {
            total
        } else {
            start.saturating_add(self.frames as usize).min(total)
        };
        (
            audio.sample_rate,
            &audio.left_slice()[start..end],
            &audio.right_slice()[start..end],
        )
    }
}

fn read_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let bytes = data.get(*pos..pos.checked_add(4)?)?;
    *pos += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Splits a framework state blob into `(params section, extra section)`.
/// `extra` is `None` when the blob carries no `ODX1` section.
fn split_state(blob: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    if blob.len() < 8 || &blob[..4] != b"ODP1" {
        return None;
    }
    let count = u32::from_le_bytes(blob[4..8].try_into().ok()?) as usize;
    let params_end = 8usize.checked_add(count.checked_mul(12)?)?;
    let params = blob.get(..params_end)?;
    let Some(rest) = blob.get(params_end..).filter(|rest| rest.len() >= 8) else {
        return Some((params, None));
    };
    if &rest[..4] != b"ODX1" {
        return Some((params, None));
    }
    let len = u32::from_le_bytes(rest[4..8].try_into().ok()?) as usize;
    Some((params, rest.get(8..8usize.checked_add(len)?)))
}

fn join_state(params: &[u8], extra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(params.len() + 8 + extra.len());
    out.extend_from_slice(params);
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(extra.len() as u32).to_le_bytes());
    out.extend_from_slice(extra);
    out
}

fn is_sampler(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::SAMPLER_ID
}

fn is_drum_rack(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::DRUM_RACK_ID
}

fn is_gm_player(plugin_id: &str) -> bool {
    plugin_id == daw_plugins::GM_PLAYER_ID
}

/// A sampler state referencing `sample` (parameters preserved from
/// `existing_state`, like `pack_full_state`), with an optional slice table
/// `(base_key, slices)`.
#[must_use]
pub fn pack_sampler_ref_state(
    existing_state: &[u8],
    sample: &SampleRef,
    slices: Option<(u8, &[(u32, u32)])>,
) -> Vec<u8> {
    // Reuse the canonical parameter packing (an empty sample keeps the
    // params section only).
    let base = daw_plugins::sampler::pack_full_state(existing_state, 1, &[], &[]);
    let params = split_state(&base).map_or(&base[..], |(params, _)| params);
    let mut extra = Vec::new();
    extra.extend_from_slice(SAMPLER_REF_MAGIC);
    extra.push(REF_VERSION);
    sample.encode(&mut extra);
    if let Some((base_key, slices)) = slices {
        let count = slices.len().min(255);
        extra.extend_from_slice(daw_plugins::sampler::SLICE_MAGIC);
        extra.push(base_key);
        extra.push(count as u8);
        for &(start, end) in &slices[..count] {
            extra.extend_from_slice(&start.to_le_bytes());
            extra.extend_from_slice(&end.to_le_bytes());
        }
    }
    join_state(params, &extra)
}

/// Parses a sampler reference extra into `(sample, trailing slice table)`.
fn parse_sampler_ref(extra: &[u8]) -> Option<(SampleRef, &[u8])> {
    if extra.len() < 5 || &extra[..4] != SAMPLER_REF_MAGIC || extra[4] != REF_VERSION {
        return None;
    }
    let mut pos = 5;
    let sample = SampleRef::decode(extra, &mut pos)?;
    Some((sample, &extra[pos..]))
}

/// `(pad index, reference)` pairs of a drum rack reference extra.
type PadRefs = Vec<(usize, SampleRef)>;

/// Splits a drum rack reference extra into `(rack without referenced PCM,
/// pad references)`.
fn parse_pad_refs(extra: &[u8]) -> Option<(&[u8], PadRefs)> {
    // A sample path may itself contain `ODPR`; the real table header is the
    // last occurrence that parses exactly to the end of the extra.
    let mut search_end = extra.len();
    while let Some(at) = extra[..search_end]
        .windows(4)
        .rposition(|window| window == PAD_REF_MAGIC)
    {
        if let Some(parsed) = parse_pad_refs_at(extra, at) {
            return Some(parsed);
        }
        search_end = at;
    }
    None
}

fn parse_pad_refs_at(extra: &[u8], at: usize) -> Option<(&[u8], PadRefs)> {
    let table = &extra[at + 4..];
    let (&count, mut rest) = table.split_first()?;
    let mut refs = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let (&pad, tail) = rest.split_first()?;
        let mut pos = 0;
        let sample = SampleRef::decode(tail, &mut pos)?;
        rest = &tail[pos..];
        if usize::from(pad) < daw_plugins::PAD_COUNT {
            refs.push((usize::from(pad), sample));
        }
    }
    rest.is_empty().then_some((&extra[..at], refs))
}

/// Every sample file a built-in sampler/drum rack state references.
#[must_use]
pub fn sample_ref_paths(plugin_id: &str, blob: &[u8]) -> Vec<String> {
    let Some((_, Some(extra))) = split_state(blob) else {
        return Vec::new();
    };
    if is_sampler(plugin_id) {
        parse_sampler_ref(extra).map_or_else(Vec::new, |(sample, _)| vec![sample.path])
    } else if is_gm_player(plugin_id) {
        // The `.sf2` is referenced by path string only; it is never routed
        // through audio decoding (expansion is a no-op for GM Player).
        daw_plugins::parse_soundfont_path(extra)
            .into_iter()
            .collect()
    } else if is_drum_rack(plugin_id) {
        parse_pad_refs(extra).map_or_else(Vec::new, |(_, refs)| {
            refs.into_iter().map(|(_, sample)| sample.path).collect()
        })
    } else {
        Vec::new()
    }
}

/// Whether `blob` is in reference form (holds sample references).
#[must_use]
pub fn has_sample_refs(plugin_id: &str, blob: &[u8]) -> bool {
    !sample_ref_paths(plugin_id, blob).is_empty()
}

/// Rewrites every referenced sample path through `map` (relink / collect).
/// Returns `None` when nothing changed.
#[must_use]
pub fn remap_sample_ref_paths(
    plugin_id: &str,
    blob: &[u8],
    mut map: impl FnMut(&str) -> Option<String>,
) -> Option<Vec<u8>> {
    edit_sample_refs(plugin_id, blob, &mut |sample, _| {
        map(&sample.path).is_some_and(|path| {
            sample.path = path;
            true
        })
    })
}

/// Whether drum pad `at` plays its whole file. A pad stores the length it was
/// loaded with either way, so tell a slice by its start, by other pads of the
/// rack playing other parts of the same file, or by the name it was given.
fn pad_plays_whole_file(refs: &[(usize, SampleRef)], at: usize, name: &str) -> bool {
    let sample = &refs[at].1;
    let named_slice = name
        .strip_prefix("Slice ")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    sample.start_frame == 0
        && (sample.frames == 0
            || !named_slice
                && refs.iter().all(|(_, other)| {
                    other.path != sample.path
                        || (other.start_frame == 0
                            && (other.frames == 0 || other.frames == sample.frames))
                }))
}

/// Runs `edit` on every reference of a state and returns the new state, or
/// `None` when nothing changed.
fn edit_sample_refs(plugin_id: &str, blob: &[u8], edit: &mut RefEdit<'_>) -> Option<Vec<u8>> {
    let (params, Some(extra)) = split_state(blob)? else {
        return None;
    };
    if is_sampler(plugin_id) {
        let (mut sample, tail) = parse_sampler_ref(extra)?;
        if !edit(&mut sample, false) {
            return None;
        }
        let mut new_extra = Vec::new();
        new_extra.extend_from_slice(SAMPLER_REF_MAGIC);
        new_extra.push(REF_VERSION);
        sample.encode(&mut new_extra);
        new_extra.extend_from_slice(tail);
        return Some(join_state(params, &new_extra));
    }
    if is_drum_rack(plugin_id) {
        let (rack, mut refs) = parse_pad_refs(extra)?;
        let metas = daw_plugins::parse_pad_metas(&join_state(params, rack));
        // Decide for every pad before the first one changes.
        let whole: Vec<bool> = (0..refs.len())
            .map(|at| pad_plays_whole_file(&refs, at, &metas[refs[at].0].name))
            .collect();
        let mut changed = false;
        for ((_, sample), whole) in refs.iter_mut().zip(whole) {
            changed |= edit(sample, whole);
        }
        return changed.then(|| join_state(params, &pad_ref_extra(rack, &refs)));
    }
    if is_gm_player(plugin_id) {
        let mut bank = SampleRef::whole(daw_plugins::parse_soundfont_path(extra)?);
        if !edit(&mut bank, false) {
            return None;
        }
        let mut new_extra = Vec::new();
        new_extra.extend_from_slice(daw_plugins::gm_player::SOUNDFONT_MAGIC);
        new_extra.extend_from_slice(&(bank.path.len() as u32).to_le_bytes());
        new_extra.extend_from_slice(bank.path.as_bytes());
        return Some(join_state(params, &new_extra));
    }
    None
}

fn pad_ref_extra(rack: &[u8], refs: &[(usize, SampleRef)]) -> Vec<u8> {
    let mut extra = rack.to_vec();
    extra.extend_from_slice(PAD_REF_MAGIC);
    extra.push(refs.len().min(255) as u8);
    for (pad, sample) in refs.iter().take(255) {
        extra.push(*pad as u8);
        sample.encode(&mut extra);
    }
    extra
}

/// Points drum rack `pad` at `sample` (reference form), keeping every
/// other pad, the pad's metadata (`meta`) and the parameters.
#[must_use]
pub fn set_pad_sample_ref(
    existing_state: &[u8],
    pad: usize,
    meta: &daw_plugins::DrumPadMeta,
    sample: SampleRef,
) -> Vec<u8> {
    if pad >= daw_plugins::PAD_COUNT {
        return existing_state.to_vec();
    }
    let (rack_blob, mut refs) = split_pad_refs(existing_state);
    // The pad's inline PCM (if any) is dropped: the reference replaces it.
    // Keep the pad's existing sample rate instead of stamping the dummy `1`
    // used by the empty PCM tuple.
    let kept_rate = meta.sample_rate.max(1);
    let rack_blob =
        daw_plugins::update_pad_in_state(&rack_blob, pad, meta, Some((kept_rate, &[], &[])));
    refs.retain(|(index, _)| *index != pad);
    refs.push((pad, sample));
    refs.sort_by_key(|(index, _)| *index);
    with_pad_refs(&rack_blob, &refs)
}

/// Updates drum rack pad metadata (reference-aware `update_pad_in_state`).
#[must_use]
pub fn update_pad_meta(
    existing_state: &[u8],
    pad: usize,
    meta: &daw_plugins::DrumPadMeta,
) -> Vec<u8> {
    let (rack_blob, refs) = split_pad_refs(existing_state);
    let updated = daw_plugins::update_pad_in_state(&rack_blob, pad, meta, None);
    with_pad_refs(&updated, &refs)
}

/// Clears drum rack `pad` (reference-aware `clear_pad_in_state`).
#[must_use]
pub fn clear_pad(existing_state: &[u8], pad: usize) -> Vec<u8> {
    let (rack_blob, mut refs) = split_pad_refs(existing_state);
    refs.retain(|(index, _)| *index != pad);
    let cleared = daw_plugins::clear_pad_in_state(&rack_blob, pad);
    with_pad_refs(&cleared, &refs)
}

/// `(state without the pad-ref table, references)`.
fn split_pad_refs(state: &[u8]) -> (Vec<u8>, PadRefs) {
    match split_state(state) {
        Some((params, Some(extra))) => match parse_pad_refs(extra) {
            Some((rack, refs)) => (join_state(params, rack), refs),
            None => (state.to_vec(), Vec::new()),
        },
        _ => (state.to_vec(), Vec::new()),
    }
}

fn with_pad_refs(state: &[u8], refs: &[(usize, SampleRef)]) -> Vec<u8> {
    if refs.is_empty() {
        return state.to_vec();
    }
    match split_state(state) {
        Some((params, Some(extra))) => join_state(params, &pad_ref_extra(extra, refs)),
        _ => state.to_vec(),
    }
}

/// A window that starts after its file ends would load as silence.
const ENDS_EARLY: &str = "the file ends before the part that should play";

/// Error from [`expand_sample_refs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRefError(pub String);

impl std::fmt::Display for SampleRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SampleRefError {}

/// Result of [`expand_sample_refs_reporting`]: the expanded state (if the
/// blob held references) plus any pad that had to be skipped because its
/// file could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedSampleRefs {
    pub state: Option<Vec<u8>>,
    pub warnings: Vec<String>,
}

/// Expands sample references into inline PCM for the plug-in, skipping (and
/// reporting) drum pads whose files cannot be loaded instead of failing the
/// whole rack. Returns `state: None` when `blob` holds no references.
pub fn expand_sample_refs_reporting(
    plugin_id: &str,
    blob: &[u8],
    mut load: impl FnMut(&str) -> Result<Arc<DecodedAudio>, String>,
) -> Result<ExpandedSampleRefs, SampleRefError> {
    let Some((params, Some(extra))) = split_state(blob) else {
        return Ok(ExpandedSampleRefs {
            state: None,
            warnings: Vec::new(),
        });
    };
    if is_sampler(plugin_id) {
        let Some((sample, slice_table)) = parse_sampler_ref(extra) else {
            return Ok(ExpandedSampleRefs {
                state: None,
                warnings: Vec::new(),
            });
        };
        let audio = load(&sample.path)
            .map_err(|err| SampleRefError(format!("sample {}: {err}", sample.path)))?;
        if sample.starts_past(audio.frame_count()) {
            return Err(SampleRefError(format!(
                "sample {}: {ENDS_EARLY}",
                sample.path
            )));
        }
        let (rate, left, right) = sample.window(&audio);
        if left.len() > daw_plugins::sampler::MAX_SAMPLE_FRAMES {
            return Err(SampleRefError(format!(
                "sample {} is longer than the sampler's {}-frame limit",
                sample.path,
                daw_plugins::sampler::MAX_SAMPLE_FRAMES
            )));
        }
        let mut pcm = daw_plugins::sampler::pack_sample_state(rate, left, right);
        pcm.extend_from_slice(slice_table);
        return Ok(ExpandedSampleRefs {
            state: Some(join_state(params, &pcm)),
            warnings: Vec::new(),
        });
    }
    if is_drum_rack(plugin_id) {
        let Some((rack, refs)) = parse_pad_refs(extra) else {
            return Ok(ExpandedSampleRefs {
                state: None,
                warnings: Vec::new(),
            });
        };
        let mut state = join_state(params, rack);
        let metas = daw_plugins::parse_pad_metas(&state);
        let mut warnings = Vec::new();
        // Inline (non-reference) pads already occupy part of the rack budget.
        let mut total_frames: usize = metas
            .iter()
            .map(|meta| meta.frame_count as usize)
            .fold(0usize, usize::saturating_add);
        for (pad, sample) in refs {
            let audio = match load(&sample.path) {
                Ok(audio) => audio,
                Err(err) => {
                    warnings.push(format!("pad {}: {}: {err}", pad + 1, sample.path));
                    continue;
                }
            };
            if sample.starts_past(audio.frame_count()) {
                warnings.push(format!("pad {}: {}: {ENDS_EARLY}", pad + 1, sample.path));
                continue;
            }
            let (rate, left, right) = sample.window(&audio);
            let frames = left.len().min(daw_plugins::MAX_PAD_FRAMES);
            if total_frames.saturating_add(frames) > daw_plugins::MAX_RACK_TOTAL_FRAMES {
                warnings.push(format!(
                    "pad {}: {} exceeds the drum rack's {}-frame sample budget",
                    pad + 1,
                    sample.path,
                    daw_plugins::MAX_RACK_TOTAL_FRAMES
                ));
                continue;
            }
            total_frames = total_frames.saturating_add(frames);
            let left = &left[..frames];
            let right = &right[..frames];
            state = daw_plugins::update_pad_in_state(
                &state,
                pad,
                &metas[pad],
                Some((rate, left, right)),
            );
        }
        return Ok(ExpandedSampleRefs {
            state: Some(state),
            warnings,
        });
    }
    Ok(ExpandedSampleRefs {
        state: None,
        warnings: Vec::new(),
    })
}

/// Expands sample references into inline PCM for the plug-in. Returns
/// `Ok(None)` when `blob` holds no references (load it as-is). `load`
/// decodes (or fetches from a cache) one audio file.
pub fn expand_sample_refs(
    plugin_id: &str,
    blob: &[u8],
    load: impl FnMut(&str) -> Result<Arc<DecodedAudio>, String>,
) -> Result<Option<Vec<u8>>, SampleRefError> {
    let expanded = expand_sample_refs_reporting(plugin_id, blob, load)?;
    expanded.into_strict_state()
}

impl ExpandedSampleRefs {
    fn into_strict_state(self) -> Result<Option<Vec<u8>>, SampleRefError> {
        if let Some(warning) = self.warnings.into_iter().next() {
            // Strict callers (offline export) must not silently render a rack
            // with a missing pad sample.
            return Err(SampleRefError(warning));
        }
        Ok(self.state)
    }
}

/// Re-attaches the reference extra of `reference_blob` (the reference-form
/// state the host last loaded) to `saved` (a state just read back from the
/// plug-in), keeping the plug-in's current parameters. Returns `None` when
/// `reference_blob` holds no references (store `saved` as-is).
#[must_use]
pub fn compact_saved_state(
    plugin_id: &str,
    saved: &[u8],
    reference_blob: &[u8],
) -> Option<Vec<u8>> {
    if !has_sample_refs(plugin_id, reference_blob) {
        return None;
    }
    let (_, Some(reference_extra)) = split_state(reference_blob)? else {
        return None;
    };
    let (saved_params, _) = split_state(saved)?;
    Some(join_state(saved_params, reference_extra))
}

/// [`expand_sample_refs`] decoding through `cache` (files already decoded
/// for the timeline are reused). Returns the bytes to load into the
/// plug-in: the expansion, or `blob` itself when it holds no references.
pub fn expand_for_plugin<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
) -> Result<std::borrow::Cow<'a, [u8]>, SampleRefError> {
    let (expanded, warnings) = expand_for_plugin_in_reporting(plugin_id, blob, cache, None)?;
    if let Some(warning) = warnings.into_iter().next() {
        return Err(SampleRefError(warning));
    }
    Ok(expanded)
}

/// Like [`expand_for_plugin`], but a drum pad whose file is missing is
/// skipped and reported instead of making the whole rack load silently.
pub fn expand_for_plugin_reporting<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
) -> Result<(std::borrow::Cow<'a, [u8]>, Vec<String>), SampleRefError> {
    expand_for_plugin_in_reporting(plugin_id, blob, cache, None)
}

/// [`expand_for_plugin`] with relative sample paths resolved against
/// `base` (the project folder).
pub fn expand_for_plugin_in<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
    base: Option<&std::path::Path>,
) -> Result<std::borrow::Cow<'a, [u8]>, SampleRefError> {
    let (expanded, warnings) = expand_for_plugin_in_reporting(plugin_id, blob, cache, base)?;
    if let Some(warning) = warnings.into_iter().next() {
        return Err(SampleRefError(warning));
    }
    Ok(expanded)
}

/// Reporting form of [`expand_for_plugin_in`].
pub fn expand_for_plugin_in_reporting<'a>(
    plugin_id: &str,
    blob: &'a [u8],
    cache: &mut crate::AudioBufferCache,
    base: Option<&std::path::Path>,
) -> Result<(std::borrow::Cow<'a, [u8]>, Vec<String>), SampleRefError> {
    // The GM Player loads its `.sf2` itself (never decoded here), and a
    // missing file would silently fall back to another SoundFont or to
    // silence. Report it like a missing sample so exports refuse to render
    // it unnoticed and live mounts can warn.
    if is_gm_player(plugin_id) {
        let paths = sample_ref_paths(plugin_id, blob);
        let mut missing = Vec::new();
        let mut first_valid_relative = None;
        for path in &paths {
            let relative = std::path::Path::new(path);
            let is_rel = relative.is_relative();
            let resolved = match base.filter(|_| is_rel) {
                Some(base) => daw_core::file_io::project_media_path(base, path),
                None => relative.to_path_buf(),
            };
            if !resolved.is_file() {
                missing.push(format!("SoundFont {path} is missing"));
            } else {
                if let Err(error) = daw_plugins::gm_player::validate_soundfont(&resolved) {
                    missing.push(format!("SoundFont {path}: {error}"));
                }
                if base.is_some() && is_rel && first_valid_relative.is_none() {
                    first_valid_relative = Some(resolved);
                }
            }
        }
        // A relative SoundFont path was validated against the project
        // directory but the plug-in would resolve it against the process CWD.
        // Hand the player the resolved absolute path inside ODSF; compacting
        // restores the project-relative form on save.
        if let Some(resolved) = first_valid_relative {
            let absolute = std::path::absolute(&resolved)
                .unwrap_or(resolved)
                .to_string_lossy()
                .into_owned();
            if let Some(rewritten) =
                remap_sample_ref_paths(plugin_id, blob, |_| Some(absolute.clone()))
            {
                return Ok((std::borrow::Cow::Owned(rewritten), missing));
            }
        }
        return Ok((std::borrow::Cow::Borrowed(blob), missing));
    }
    let expanded = expand_sample_refs_reporting(plugin_id, blob, |path| {
        let relative = std::path::Path::new(path);
        let joined;
        let resolved = match base.filter(|_| relative.is_relative()) {
            Some(base) => {
                joined = daw_core::file_io::project_media_path(base, path);
                joined.as_path()
            }
            None => relative,
        };
        cache.load_or_get(resolved).map_err(|err| err.to_string())
    })?;
    Ok(match expanded.state {
        Some(state) => (std::borrow::Cow::Owned(state), expanded.warnings),
        None => (std::borrow::Cow::Borrowed(blob), expanded.warnings),
    })
}

/// Every sample file referenced by any built-in sampler/drum rack in the
/// project (instruments and inserts, frozen tracks included).
#[must_use]
pub fn project_sample_paths(project: &daw_core::Project) -> Vec<String> {
    let mut paths: Vec<String> = project
        .tracks
        .iter()
        .flat_map(|track| track.clap_instrument.iter().chain(&track.clap_effects))
        .chain(&project.master_effects)
        .flat_map(|cfg| sample_ref_paths(&cfg.plugin_id, &cfg.state_blob))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Rewrites every referenced sample path in the project through `map`
/// (relink, Collect All). Returns how many plug-in states changed; only
/// tracks that change are copied.
pub fn remap_project_sample_paths(
    project: &mut daw_core::Project,
    mut map: impl FnMut(&str) -> Option<String>,
) -> usize {
    edit_project_sample_refs(project, |_| true, &mut |sample, _| {
        map(&sample.path).is_some_and(|path| {
            sample.path = path;
            true
        })
    })
}

/// Relink only GM Player banks; PCM clip/sampler references are not SoundFonts.
pub fn relink_project_soundfont(
    project: &mut daw_core::Project,
    previous: &Path,
    replacement: &Path,
) {
    edit_project_sample_refs(project, is_gm_player, &mut |bank, _| {
        let found = Path::new(&bank.path) == previous;
        if found {
            bank.path = replacement.to_string_lossy().into_owned();
        }
        found
    });
}

/// Sampler and drum pad references that a file is too short for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShortRefs {
    /// The part they play starts after the end of the file.
    pub silent: usize,
    /// The part they play starts inside the file and ends after it. A drum
    /// pad playing its whole file is not one: it plays the new length.
    pub cut: usize,
}

/// How a file of `file_frames` frames would shorten the samplers and drum
/// pads that play `path`.
#[must_use]
pub fn short_refs(project: &daw_core::Project, path: &Path, file_frames: usize) -> ShortRefs {
    let mut short = ShortRefs::default();
    for cfg in project
        .tracks
        .iter()
        .flat_map(|track| track.clap_instrument.iter().chain(&track.clap_effects))
        .chain(&project.master_effects)
        .filter(|cfg| !is_gm_player(&cfg.plugin_id))
    {
        let _ = edit_sample_refs(&cfg.plugin_id, &cfg.state_blob, &mut |sample, whole| {
            if Path::new(&sample.path) == path {
                if sample.starts_past(file_frames) {
                    short.silent += 1;
                } else if !whole && sample.is_cut_by(file_frames) {
                    short.cut += 1;
                }
            }
            false
        });
    }
    short
}

/// A decoded audio file can replace sampler and drum references, but never a
/// GM bank. Slices and sampler windows keep the part they play. A drum pad
/// playing its whole file takes the length of the new one. A reference whose
/// part starts after the replacement ends keeps the old path, so it is still
/// reported as missing instead of playing silence (see [`short_refs`]).
pub fn relink_project_pcm(
    project: &mut daw_core::Project,
    previous: &Path,
    replacement: &Path,
    file_frames: usize,
) -> usize {
    // Expansion truncates a pad to MAX_PAD_FRAMES. Storing more would
    // over-count the rack's total in `pad_sample_frames`.
    let pad_frames =
        u32::try_from(file_frames.min(daw_plugins::MAX_PAD_FRAMES)).unwrap_or(u32::MAX);
    edit_project_sample_refs(project, |id| !is_gm_player(id), &mut |sample, whole| {
        if Path::new(&sample.path) != previous || sample.starts_past(file_frames) {
            return false;
        }
        sample.path = replacement.to_string_lossy().into_owned();
        if whole {
            sample.frames = pad_frames;
        }
        true
    })
}

fn edit_project_sample_refs(
    project: &mut daw_core::Project,
    include: impl Fn(&str) -> bool,
    edit: &mut RefEdit<'_>,
) -> usize {
    let mut changed = 0;
    let apply = |cfg: &mut daw_core::ClapPluginConfig, edit: &mut RefEdit<'_>| {
        if include(&cfg.plugin_id)
            && let Some(blob) = edit_sample_refs(&cfg.plugin_id, &cfg.state_blob, edit)
        {
            cfg.state_blob = blob.into();
            true
        } else {
            false
        }
    };
    for shared in &mut project.tracks {
        let needs = shared
            .clap_instrument
            .iter()
            .chain(&shared.clap_effects)
            .any(|cfg| include(&cfg.plugin_id) && has_sample_refs(&cfg.plugin_id, &cfg.state_blob));
        if !needs {
            continue;
        }
        let track = &mut **shared;
        for cfg in track
            .clap_instrument
            .iter_mut()
            .chain(track.clap_effects.iter_mut())
        {
            changed += usize::from(apply(cfg, edit));
        }
    }
    for cfg in &mut project.master_effects {
        changed += usize::from(apply(cfg, edit));
    }
    changed
}

/// Frames held by each drum rack pad, whether inline or referenced (a
/// reference stores the window length taken when it was loaded).
#[must_use]
pub fn pad_sample_frames(state: &[u8]) -> [usize; daw_plugins::PAD_COUNT] {
    let (rack, refs) = split_pad_refs(state);
    let metas = daw_plugins::parse_pad_metas(&rack);
    let mut frames: [usize; daw_plugins::PAD_COUNT] =
        std::array::from_fn(|pad| metas[pad].frame_count as usize);
    for (pad, sample) in refs {
        if sample.frames > 0 {
            frames[pad] = sample.frames as usize;
        }
    }
    frames
}

/// Whole-file references from older sessions do not carry a frame
/// count. They must be measured before accepting another pad.
#[must_use]
pub fn unmeasured_pad_refs(state: &[u8]) -> Vec<(usize, SampleRef)> {
    split_pad_refs(state)
        .1
        .into_iter()
        .filter(|(_, r)| r.frames == 0)
        .collect()
}

/// The reference of drum rack `pad`, if it holds one.
#[must_use]
pub fn pad_sample_ref(state: &[u8], pad: usize) -> Option<SampleRef> {
    split_pad_refs(state)
        .1
        .into_iter()
        .find_map(|(index, sample)| (index == pad).then_some(sample))
}

/// The sampler's reference, if its state holds one.
#[must_use]
pub fn sampler_sample_ref(state: &[u8]) -> Option<SampleRef> {
    let (_, Some(extra)) = split_state(state)? else {
        return None;
    };
    parse_sampler_ref(extra).map(|(sample, _)| sample)
}

/// A single, unsliced sampler source. Sliced samples can map many keys
/// to different material and must not be inferred as a fixed drum voice.
#[must_use]
pub fn sampler_unsliced_ref(state: &[u8]) -> Option<SampleRef> {
    let (_, Some(extra)) = split_state(state)? else {
        return None;
    };
    let (reference, trailing) = parse_sampler_ref(extra)?;
    trailing.is_empty().then_some(reference)
}

/// Drum rack pad metadata with referenced pads' frame counts filled in
/// (the reference form stores no PCM, so the rack alone reports 0).
#[must_use]
pub fn pad_metas(state: &[u8]) -> [daw_plugins::DrumPadMeta; daw_plugins::PAD_COUNT] {
    pad_metas_with_references(state).0
}

/// Inspect source presence and headers together without decoding audio or
/// cloning a potentially large inline rack. A legacy whole-file reference
/// is still a possible sample source when its stored frame count is zero.
#[must_use]
pub fn pad_metas_with_references(
    state: &[u8],
) -> (
    [daw_plugins::DrumPadMeta; daw_plugins::PAD_COUNT],
    [bool; daw_plugins::PAD_COUNT],
) {
    let (rack, refs) = split_state(state)
        .and_then(|(_, extra)| extra.and_then(parse_pad_refs))
        .unwrap_or((state, Vec::new()));
    // The rack parser accepts both its raw payload and a full state blob.
    let mut metas = daw_plugins::parse_pad_metas(rack);
    let mut referenced = [false; daw_plugins::PAD_COUNT];
    for (pad, sample) in refs {
        referenced[pad] = true;
        // `frames: 0` means "to the end of the file"; the rack metadata is
        // the only available length hint, so do not overwrite it with zero.
        if sample.frames > 0 {
            metas[pad].frame_count = sample.frames;
        }
    }
    (metas, referenced)
}

/// Min/max peaks of a referenced sample window from already-decoded audio.
#[must_use]
pub fn window_peaks(audio: &DecodedAudio, sample: &SampleRef, buckets: usize) -> Vec<(f32, f32)> {
    let (_, left, right) = sample.window(audio);
    let frames = left.len().min(right.len());
    let buckets = buckets.clamp(1, 4096);
    if frames == 0 {
        return Vec::new();
    }
    (0..buckets)
        .map(|bucket| {
            let from = bucket * frames / buckets;
            let to = ((bucket + 1) * frames / buckets).max(from + 1).min(frames);
            left[from..to]
                .iter()
                .zip(&right[from..to])
                .fold((0.0_f32, 0.0_f32), |(lo, hi), (l, r)| {
                    (lo.min(l.min(*r)), hi.max(l.max(*r)))
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(frames: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..frames).map(|i| i as f32 / frames as f32).collect();
        Arc::new(DecodedAudio::from_channels(
            44_100,
            left.clone(),
            left.iter().map(|s| -s).collect(),
            Vec::new(),
        ))
    }

    #[test]
    fn sampler_and_drum_waveforms_show_stereo_energy_in_every_storage_form() {
        // Discard the bookends: a peak outside the referenced window must not
        // mask a flat display. Inside are a side-only attack, a right-only
        // accent, and silence. Their envelopes are known without a mono sum.
        let left = [1., -0.75, 0.25, 0., 0., 0., 0., -1.];
        let right = [-1., 0.75, -0.25, -0.5, 0.875, 0., 0., 1.];
        let audio = DecodedAudio::from_channels(48_000, left.to_vec(), right.to_vec(), vec![]);
        let reference = SampleRef {
            path: "side.wav".into(),
            start_frame: 1,
            frames: 6,
        };
        let left = &left[1..7];
        let right = &right[1..7];
        let sampler = daw_plugins::sampler::pack_sample_state(48_000, left, right);
        let rack = daw_plugins::update_pad_in_state(
            &[],
            1,
            &daw_plugins::DrumPadMeta::default(),
            Some((48_000, left, right)),
        );
        let expected = [(-0.75, 0.75), (-0.5, 0.875), (0., 0.)];
        for (format, envelope) in [
            ("referenced window", window_peaks(&audio, &reference, 3)),
            (
                "embedded sampler",
                daw_plugins::host_api::sampler::peaks(&sampler, 3),
            ),
            (
                "embedded drum pad",
                daw_plugins::decode_pad_peaks(&rack, 1, 3),
            ),
        ] {
            assert_eq!(envelope, expected, "{format}");
        }
    }

    fn rack(pads: &[(&str, &str, u32, u32)]) -> Vec<u8> {
        let mut state = Vec::new();
        for (pad, &(name, path, start_frame, frames)) in pads.iter().enumerate() {
            let meta = daw_plugins::DrumPadMeta {
                name: name.into(),
                ..Default::default()
            };
            let sample = SampleRef {
                path: path.into(),
                start_frame,
                frames,
            };
            state = set_pad_sample_ref(&state, pad, &meta, sample);
        }
        state
    }

    fn song(plugin_id: &str, state: Vec<u8>) -> daw_core::Project {
        let mut project = daw_core::Project::demo_4bar();
        let track = project.add_track("Track").unwrap();
        project.track_mut(track).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: plugin_id.into(),
            state_blob: state.into(),
            ..Default::default()
        });
        project
    }

    fn state(project: &daw_core::Project) -> &[u8] {
        let track = project.tracks.last().unwrap();
        &track.clap_instrument.as_ref().unwrap().state_blob
    }

    fn pads(project: &daw_core::Project, count: usize) -> Vec<(String, u32, u32)> {
        (0..count)
            .map(|pad| pad_sample_ref(state(project), pad).unwrap())
            .map(|sample| (sample.path, sample.start_frame, sample.frames))
            .collect()
    }

    #[test]
    fn relinking_keeps_slices_and_refreshes_whole_pads() {
        // Renamed slices, one untouched lone first slice, two whole pads.
        let pads_before = [
            ("Kick", "loop.wav", 0, 1000),
            ("Slice 2", "loop.wav", 1000, 1500),
            ("Tail", "loop.wav", 2500, 500),
        ];
        let mut sliced = song(daw_plugins::DRUM_RACK_ID, rack(&pads_before));
        let (old, new) = (Path::new("loop.wav"), Path::new("moved/loop.wav"));
        assert_eq!(short_refs(&sliced, old, 3000), ShortRefs::default());
        assert_eq!(relink_project_pcm(&mut sliced, old, new, 3000), 1);
        let expected = |path: &str| -> Vec<_> {
            pads_before
                .iter()
                .map(|&(_, _, start, frames)| (path.to_owned(), start, frames))
                .collect()
        };
        assert_eq!(pads(&sliced, 3), expected("moved/loop.wav"));

        let mut alone = song(
            daw_plugins::DRUM_RACK_ID,
            rack(&[("Slice 1", "loop.wav", 0, 1000)]),
        );
        relink_project_pcm(&mut alone, old, new, 3000);
        assert_eq!(pads(&alone, 1), [("moved/loop.wav".to_owned(), 0, 1000)]);

        // The same one-shot twice, next to a slice of another file.
        let mut whole = song(
            daw_plugins::DRUM_RACK_ID,
            rack(&[
                ("Snare", "loop.wav", 0, 800),
                ("Snare low", "loop.wav", 0, 800),
                ("Slice 2", "other.wav", 40, 90),
            ]),
        );
        assert_eq!(short_refs(&whole, old, 400), ShortRefs::default());
        relink_project_pcm(&mut whole, old, new, 3000);
        assert_eq!(
            pads(&whole, 3),
            [
                ("moved/loop.wav".to_owned(), 0, 3000),
                ("moved/loop.wav".to_owned(), 0, 3000),
                ("other.wav".to_owned(), 40, 90),
            ]
        );
    }

    #[test]
    fn a_reference_the_replacement_is_too_short_for_stays_missing() {
        let (old, new) = (Path::new("loop.wav"), Path::new("short.wav"));
        let mut sliced = song(
            daw_plugins::DRUM_RACK_ID,
            rack(&[
                ("Slice 1", "loop.wav", 0, 1000),
                ("Slice 2", "loop.wav", 1000, 1500),
                ("Slice 3", "loop.wav", 2500, 500),
            ]),
        );
        let short = short_refs(&sliced, old, 2000);
        assert_eq!(short, ShortRefs { silent: 1, cut: 1 });
        relink_project_pcm(&mut sliced, old, new, 2000);
        assert_eq!(
            pads(&sliced, 3),
            [
                ("short.wav".to_owned(), 0, 1000),
                ("short.wav".to_owned(), 1000, 1500),
                ("loop.wav".to_owned(), 2500, 500),
            ]
        );

        let window = SampleRef {
            path: "loop.wav".into(),
            start_frame: 2000,
            frames: 600,
        };
        let sampler = pack_sampler_ref_state(&[], &window, Some((36, &[(0, 300), (300, 600)])));
        let mut sampler = song(daw_plugins::SAMPLER_ID, sampler);
        let before = sampler.clone();
        assert_eq!(
            short_refs(&sampler, old, 2000),
            ShortRefs { silent: 1, cut: 0 }
        );
        assert_eq!(relink_project_pcm(&mut sampler, old, new, 2000), 0);
        assert_eq!(sampler, before);
        // One frame more and it can play again.
        assert_eq!(relink_project_pcm(&mut sampler, old, new, 2001), 1);
        let relinked = sampler_sample_ref(state(&sampler)).unwrap();
        assert_eq!((relinked.start_frame, relinked.frames), (2000, 600));
    }

    #[test]
    fn a_window_past_the_end_of_its_file_is_an_error_not_silence() {
        let sample = SampleRef {
            path: "loop.wav".into(),
            start_frame: 500,
            frames: 100,
        };
        let sampler = pack_sampler_ref_state(&[], &sample, None);
        let expand = |id: &str, state: &[u8], frames: usize| {
            expand_sample_refs_reporting(id, state, |_| Ok(audio(frames)))
        };
        let error = expand(daw_plugins::SAMPLER_ID, &sampler, 500).unwrap_err();
        assert!(error.0.contains("ends before"), "{error}");
        assert!(expand(daw_plugins::SAMPLER_ID, &sampler, 501).is_ok());

        let kit = rack(&[
            ("Slice 1", "loop.wav", 0, 100),
            ("Slice 2", "loop.wav", 500, 100),
        ]);
        let expanded = expand(daw_plugins::DRUM_RACK_ID, &kit, 500).unwrap();
        assert_eq!(expanded.warnings.len(), 1);
        assert!(expanded.warnings[0].starts_with("pad 2: loop.wav: the file ends before"));
        let metas = daw_plugins::parse_pad_metas(&expanded.state.unwrap());
        assert_eq!((metas[0].frame_count, metas[1].frame_count), (100, 0));
    }

    #[test]
    fn drum_rack_path_containing_the_pad_magic_still_parses() {
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("Media/ODPR/kick.wav"));
        state = set_pad_sample_ref(&state, 2, &meta, SampleRef::whole("snare.wav"));
        let mut paths = sample_ref_paths(daw_plugins::DRUM_RACK_ID, &state);
        paths.sort();
        assert_eq!(paths, ["Media/ODPR/kick.wav", "snare.wav"]);
        let kick = pad_sample_ref(&state, 0).unwrap();
        assert_eq!(kick.path, "Media/ODPR/kick.wav");
    }

    #[test]
    fn drum_rack_expansion_reports_the_total_frame_budget() {
        // Audit #22: pads past the rack budget were silently skipped.
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = Vec::new();
        for pad in 0..10 {
            state = set_pad_sample_ref(
                &state,
                pad,
                &meta,
                SampleRef::whole(format!("pad{pad}.wav")),
            );
        }
        let audio = audio(480_000);
        let expanded = expand_sample_refs_reporting(daw_plugins::DRUM_RACK_ID, &state, |_| {
            Ok(Arc::clone(&audio))
        })
        .unwrap();
        assert_eq!(
            expanded.warnings.len(),
            2,
            "10 x 480k frames exceeds the 4M budget: {:?}",
            expanded.warnings
        );
        assert!(expanded.warnings[0].contains("sample budget"));
        // Exercise the same strict conversion as offline export without
        // rebuilding almost four million frames of packed rack state.
        assert!(
            expanded
                .into_strict_state()
                .unwrap_err()
                .0
                .contains("sample budget")
        );
    }

    #[test]
    fn pad_reference_keeps_its_sample_rate() {
        // Audit #22: clearing PCM used to stamp sample_rate = 1 on the pad.
        let meta = daw_plugins::DrumPadMeta {
            sample_rate: 44_100,
            ..Default::default()
        };
        let state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        let metas = daw_plugins::parse_pad_metas(&state);
        assert_eq!(metas[0].sample_rate, 44_100);
    }

    #[cfg(unix)]
    #[test]
    fn windows_authored_sampler_reads_the_relocated_sample_without_timeline_audio() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("Media");
        std::fs::create_dir(&media).unwrap();
        let wav = media.join("reed.wav");
        crate::audio_input::write_recording_wav(&wav, 48_000, &[0.2; 960]).unwrap();
        let expand = |path: String| {
            let state = pack_sampler_ref_state(&[], &SampleRef::whole(path), None);
            expand_for_plugin_in(
                daw_plugins::SAMPLER_ID,
                &state,
                &mut crate::AudioBufferCache::default(),
                Some(dir.path()),
            )
            .unwrap()
            .into_owned()
        };
        let portable = expand(r"Media\reed.wav".into());
        assert_eq!(portable, expand(wav.to_string_lossy().into_owned()));
        let literal = dir.path().join(r"Media\reed.wav");
        crate::audio_input::write_recording_wav(&literal, 48_000, &[0.6; 960]).unwrap();
        assert_ne!(portable, expand(r"Media\reed.wav".into()));
    }

    #[test]
    fn relative_gm_soundfont_is_resolved_against_the_project_directory() {
        // Audit #3: the path was validated against the project dir but the
        // player resolved it against its process CWD.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gm.sf2"), b"not a real font").unwrap();
        let state = daw_plugins::pack_gm_state("gm.sf2", 0, false, 0, 0.0, 0.0, 0.0);
        let mut cache = crate::AudioBufferCache::default();
        let (expanded, warnings) = expand_for_plugin_in_reporting(
            daw_plugins::GM_PLAYER_ID,
            &state,
            &mut cache,
            Some(dir.path()),
        )
        .unwrap();
        assert_eq!(warnings.len(), 1, "invalid font must be reported");
        let std::borrow::Cow::Owned(bytes) = expanded else {
            panic!("relative SoundFont must be rewritten");
        };
        let path = daw_plugins::gm_soundfont_path(&bytes).unwrap();
        let path = std::path::Path::new(&path);
        assert!(path.is_absolute(), "{path:?}");
        assert_eq!(path, dir.path().join("gm.sf2"));
    }

    #[test]
    fn relative_base_gm_soundfont_is_absolutized() {
        let cwd = std::env::current_dir().unwrap();
        let dir = tempfile::tempdir_in(&cwd).unwrap();
        std::fs::write(dir.path().join("gm.sf2"), b"not a real font").unwrap();
        let rel_base = dir.path().strip_prefix(&cwd).unwrap();
        assert!(rel_base.is_relative(), "{rel_base:?}");
        let state = daw_plugins::pack_gm_state("gm.sf2", 0, false, 0, 0.0, 0.0, 0.0);
        let mut cache = crate::AudioBufferCache::default();
        let (expanded, _) = expand_for_plugin_in_reporting(
            daw_plugins::GM_PLAYER_ID,
            &state,
            &mut cache,
            Some(rel_base),
        )
        .unwrap();
        let std::borrow::Cow::Owned(bytes) = expanded else {
            panic!("relative SoundFont with relative base must be rewritten");
        };
        let path = daw_plugins::gm_soundfont_path(&bytes).unwrap();
        let path = std::path::Path::new(&path);
        assert!(path.is_absolute(), "expected absolute path, got {path:?}");
        assert_eq!(
            std::fs::canonicalize(path).unwrap(),
            std::fs::canonicalize(dir.path().join("gm.sf2")).unwrap()
        );
    }

    #[test]
    fn drum_rack_expansion_skips_missing_pads_but_keeps_the_rest() {
        let meta = daw_plugins::DrumPadMeta::default();
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        state = set_pad_sample_ref(&state, 1, &meta, SampleRef::whole("missing.wav"));
        let load = |path: &str| {
            if path == "kick.wav" {
                Ok(audio(1_000))
            } else {
                Err("file not found".to_owned())
            }
        };
        assert!(
            expand_sample_refs(daw_plugins::DRUM_RACK_ID, &state, load)
                .unwrap_err()
                .0
                .contains("missing.wav")
        );
        let expanded =
            expand_sample_refs_reporting(daw_plugins::DRUM_RACK_ID, &state, load).unwrap();
        assert_eq!(expanded.warnings.len(), 1);
        assert!(expanded.warnings[0].contains("missing.wav"));
        let frames = pad_sample_frames(&expanded.state.unwrap());
        assert_eq!(frames[0], 1_000, "valid pad kept its PCM");
        assert_eq!(frames[1], 0, "missing pad stays silent");
    }

    #[test]
    fn sampler_reference_expands_to_the_same_state_as_inline_pcm() {
        let source = audio(1_000);
        let sample = SampleRef {
            path: "kick.wav".into(),
            start_frame: 100,
            frames: 500,
        };
        let slices = [(0_u32, 250_u32), (250, 500)];
        let reference = pack_sampler_ref_state(&[], &sample, Some((36, &slices)));
        assert!(reference.len() < 400, "reference form is tiny");
        assert_eq!(
            sample_ref_paths(daw_plugins::SAMPLER_ID, &reference),
            ["kick.wav"]
        );
        let expanded = expand_sample_refs(daw_plugins::SAMPLER_ID, &reference, |path| {
            assert_eq!(path, "kick.wav");
            Ok(Arc::clone(&source))
        })
        .unwrap()
        .unwrap();
        let inline = daw_plugins::sampler::pack_sliced_sampler_state(
            &[],
            44_100,
            &source.left_slice()[100..600],
            &source.right_slice()[100..600],
            36,
            &slices,
        );
        assert_eq!(expanded, inline);
        // Saving back from the plug-in compacts to the reference again,
        // keeping the plug-in's (possibly edited) parameters.
        let compact = compact_saved_state(daw_plugins::SAMPLER_ID, &expanded, &reference).unwrap();
        assert_eq!(compact, reference);
        // Inline blobs are left alone.
        assert_eq!(
            expand_sample_refs(daw_plugins::SAMPLER_ID, &inline, |_| unreachable!()).unwrap(),
            None
        );
        assert!(compact_saved_state(daw_plugins::SAMPLER_ID, &inline, &inline).is_none());
    }

    #[test]
    fn drum_rack_pad_references_round_trip_with_meta_edits() {
        let kick = audio(800);
        let snare = audio(300);
        let meta = daw_plugins::DrumPadMeta {
            one_shot: true,
            ..Default::default()
        };
        let mut state = set_pad_sample_ref(&[], 0, &meta, SampleRef::whole("kick.wav"));
        state = set_pad_sample_ref(&state, 2, &meta, SampleRef::whole("snare.wav"));
        assert!(state.len() < 2_000);
        let quieter = daw_plugins::DrumPadMeta {
            gain_db: -6.0,
            ..meta.clone()
        };
        state = update_pad_meta(&state, 0, &quieter);
        let mut paths = sample_ref_paths(daw_plugins::DRUM_RACK_ID, &state);
        paths.sort();
        assert_eq!(paths, ["kick.wav", "snare.wav"]);
        let expanded = expand_sample_refs(daw_plugins::DRUM_RACK_ID, &state, |path| {
            Ok(if path == "kick.wav" {
                Arc::clone(&kick)
            } else {
                Arc::clone(&snare)
            })
        })
        .unwrap()
        .unwrap();
        let metas = daw_plugins::parse_pad_metas(&expanded);
        assert_eq!(metas[0].frame_count, 800);
        assert_eq!(metas[0].gain_db, -6.0, "meta edit survives expansion");
        assert_eq!(metas[2].frame_count, 300);
        assert_eq!(metas[1].frame_count, 0);
        let compact = compact_saved_state(daw_plugins::DRUM_RACK_ID, &expanded, &state).unwrap();
        assert_eq!(compact, state);

        // Clearing a pad removes its reference.
        let cleared = clear_pad(&state, 0);
        assert_eq!(
            sample_ref_paths(daw_plugins::DRUM_RACK_ID, &cleared),
            ["snare.wav"]
        );
        // Relink rewrites paths.
        let relinked = remap_sample_ref_paths(daw_plugins::DRUM_RACK_ID, &cleared, |p| {
            Some(format!("Media/{p}"))
        })
        .unwrap();
        assert_eq!(
            sample_ref_paths(daw_plugins::DRUM_RACK_ID, &relinked),
            ["Media/snare.wav"]
        );
    }

    #[test]
    fn missing_files_fail_with_a_clear_error() {
        let reference = pack_sampler_ref_state(&[], &SampleRef::whole("gone.wav"), None);
        let err = expand_sample_refs(daw_plugins::SAMPLER_ID, &reference, |_| {
            Err("not found".into())
        })
        .unwrap_err();
        assert!(err.0.contains("gone.wav"), "{err}");
    }

    #[test]
    fn a_mounted_sampler_round_trips_its_reference() {
        use crate::clap_host::{BUILTIN_BUNDLE_PATH, ClapPluginRole, LoadedClapPlugin};
        let dir = std::env::temp_dir().join(format!("overdaw_sref_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("hit.wav");
        let tone: Vec<f32> = (0..9_600)
            .map(|i| ((i as f32) * 0.03).sin() * 0.4)
            .collect();
        let interleaved: Vec<f32> = tone.iter().flat_map(|&s| [s, s]).collect();
        crate::audio_input::write_recording_wav(&wav, 48_000, &interleaved).unwrap();

        let reference = pack_sampler_ref_state(
            &[],
            &SampleRef::whole(wav.to_string_lossy().into_owned()),
            None,
        );
        let mut cache = crate::AudioBufferCache::default();
        let expanded = expand_for_plugin(daw_plugins::SAMPLER_ID, &reference, &mut cache)
            .unwrap()
            .into_owned();
        assert!(expanded.len() > 9_600 * 8, "plug-in receives inline PCM");
        let (mut sampler, node) = LoadedClapPlugin::load_from_path(
            std::path::Path::new(BUILTIN_BUNDLE_PATH),
            daw_plugins::SAMPLER_ID,
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            Some(&expanded),
        )
        .unwrap();
        let saved = sampler.save_state().unwrap();
        assert_eq!(saved, expanded, "plug-in holds the expanded sample");
        let compact = compact_saved_state(daw_plugins::SAMPLER_ID, &saved, &reference).unwrap();
        assert_eq!(compact, reference, "the project keeps only the reference");
        sampler.deactivate_node(node);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_gm_soundfont_is_reported_not_silently_rendered() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("gm.sf2");
        std::fs::write(&present, b"sf2").unwrap();
        let mut cache = crate::AudioBufferCache::default();
        let blob =
            daw_plugins::pack_gm_state(&present.to_string_lossy(), 0, false, 0, 0.0, 0.0, 0.0);
        let (state, warnings) =
            expand_for_plugin_in_reporting(daw_plugins::GM_PLAYER_ID, &blob, &mut cache, None)
                .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("SoundFont"));
        assert_eq!(state.as_ref(), blob.as_slice(), "GM state passes through");
        std::fs::write(&present, b"").unwrap();
        assert!(expand_for_plugin_in(daw_plugins::GM_PLAYER_ID, &blob, &mut cache, None).is_err());
        // Relative paths resolve against the project folder.
        let relative = daw_plugins::pack_gm_state("gm.sf2", 0, false, 0, 0.0, 0.0, 0.0);
        let (_, warnings) = expand_for_plugin_in_reporting(
            daw_plugins::GM_PLAYER_ID,
            &relative,
            &mut cache,
            Some(dir.path()),
        )
        .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("SoundFont"));
        let gone = daw_plugins::pack_gm_state(
            &dir.path().join("moved.sf2").to_string_lossy(),
            0,
            false,
            0,
            0.0,
            0.0,
            0.0,
        );
        let (_, warnings) =
            expand_for_plugin_in_reporting(daw_plugins::GM_PLAYER_ID, &gone, &mut cache, None)
                .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("SoundFont"), "{warnings:?}");
    }
}
