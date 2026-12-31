//! Built-in and discovered CLAP/VST3/LV2/AU plug-in resolution, preset loading,
//! and parameter introspection/mutation helpers.

use daw_core::ClapPluginConfig;
use daw_engine::DiscoveredClapPlugin;
use daw_engine::clap_host::BUILTIN_BUNDLE_PATH;
use daw_plugins::{
    Chorus, Compressor, Delay, DrumRack, Drums, Eq, FmKeys, GM_PLAYER_ID, GmPlayer, Kernel,
    Limiter, ParamSpec, PluginInfo, Reverb, Sampler, Saturator, Unit, merge_preset_state,
    preset_state, presets::factory_presets_for,
};
use serde::Serialize;
use serde_json::{Map, Value};

const ODP1_MAGIC: &[u8; 4] = b"ODP1";

/// Serializable parameter descriptor returned to MCP clients.
#[derive(Debug, Clone, Serialize)]
pub struct ParamDto {
    pub id: u32,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stepped: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub readonly: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unit: String,
    pub display: String,
}

/// Summary of one available plug-in (built-in or third-party). Its JSON
/// leaves out empty and false fields: a scanned machine can list hundreds.
#[derive(Debug, Clone, Serialize)]
pub struct PluginCatalogEntry {
    pub plugin_id: String,
    pub name: String,
    /// `"builtin"`, `"CLAP"`, `"VST3"`, `"LV2"` or `"AU"`.
    pub format: &'static str,
    /// Where the plug-in was found; mounting goes by ID, so it is not sent.
    #[serde(skip)]
    pub bundle_path: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
    pub is_instrument: bool,
    pub is_effect: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_sidechain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub factory_presets: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamDto>,
}

/// Returns static metadata for every built-in OverDAW plug-in.
#[must_use]
pub fn all_builtin_infos() -> [&'static PluginInfo; 15] {
    [
        &Drums::INFO,
        &DrumRack::INFO,
        &FmKeys::INFO,
        &Sampler::INFO,
        &GmPlayer::INFO,
        &Chorus::INFO,
        &Compressor::INFO,
        &daw_plugins::DynamicEq::<false>::INFO,
        &daw_plugins::DynamicEq::<true>::INFO,
        &daw_plugins::TransientShaper::INFO,
        &Delay::INFO,
        &Eq::INFO,
        &Limiter::INFO,
        &Reverb::INFO,
        &Saturator::INFO,
    ]
}

/// Looks up built-in `PluginInfo` by ID or common alias (`"drums"`, `"fm-keys"`, `"eq"`, etc.).
#[must_use]
pub fn find_builtin_info(query: &str) -> Option<&'static PluginInfo> {
    let norm = query.trim().to_ascii_lowercase();
    let canonical = match norm.as_str() {
        "drums" | "overdaw drums" | "drum" => daw_plugins::DRUMS_ID,
        "drum-rack" | "drum_rack" | "drum rack" | "overdaw drum rack" | "rack" => {
            daw_plugins::DRUM_RACK_ID
        }
        "fm-keys" | "fm_keys" | "fm keys" | "keys" | "ep" | "overdaw fm keys" => {
            "org.overdaw.fm-keys"
        }
        "sampler" | "overdaw sampler" => daw_plugins::SAMPLER_ID,
        "gm-player" | "gm_player" | "gm" | "soundfont" => GM_PLAYER_ID,
        "chorus" | "overdaw chorus" => "org.overdaw.chorus",
        "compressor" | "comp" | "overdaw compressor" => daw_plugins::COMPRESSOR_ID,
        "dynamic_eq" | "dynamic-eq" => daw_plugins::DYNAMIC_EQ_ID,
        "dynamic_eq_ahead" => daw_plugins::LOOKAHEAD_EQ_ID,
        "transient_shaper" | "transient-shaper" => daw_plugins::TRANSIENT_ID,
        "delay" | "overdaw delay" => daw_plugins::DELAY_ID,
        "eq" | "overdaw eq" => daw_plugins::EQ_ID,
        "limiter" | "overdaw limiter" => daw_plugins::LIMITER_ID,
        "reverb" | "overdaw reverb" => daw_plugins::REVERB_ID,
        "saturator" | "sat" | "overdaw saturator" => daw_plugins::SATURATOR_ID,
        _ => norm.as_str(),
    };
    all_builtin_infos().into_iter().find(|info| {
        info.id.eq_ignore_ascii_case(canonical) || info.name.eq_ignore_ascii_case(query.trim())
    })
}

fn builtin_instrument(id: &str) -> bool {
    matches!(
        id,
        daw_plugins::DRUMS_ID
            | daw_plugins::DRUM_RACK_ID
            | "org.overdaw.fm-keys"
            | daw_plugins::SAMPLER_ID
            | GM_PLAYER_ID
    )
}

/// Builds a combined plug-in catalog covering built-ins (with presets & params) and discovered third-party plug-ins.
#[must_use]
pub fn build_plugin_catalog(discovered: &[DiscoveredClapPlugin]) -> Vec<PluginCatalogEntry> {
    let mut entries = Vec::new();
    for info in all_builtin_infos() {
        let is_instrument = builtin_instrument(info.id);
        let has_sidechain = info.has_sidechain;
        entries.push(PluginCatalogEntry {
            plugin_id: info.id.to_owned(),
            name: info.name.to_owned(),
            format: "builtin",
            bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
            builtin: true,
            is_instrument,
            is_effect: !is_instrument,
            has_sidechain,
            vendor: Some(daw_plugins::VENDOR.to_owned()),
            factory_presets: factory_presets_for(info.id)
                .into_iter()
                .map(|p| p.name.to_owned())
                .collect(),
            params: info
                .params
                .iter()
                .map(|spec| param_dto_from_spec(spec, spec.default))
                .collect(),
        });
    }
    for d in discovered {
        if find_builtin_info(&d.id).is_some() {
            continue;
        }
        entries.push(PluginCatalogEntry {
            plugin_id: d.id.clone(),
            name: d.name.clone(),
            format: d.format_name(),
            bundle_path: d.path.display().to_string(),
            builtin: false,
            is_instrument: d.is_instrument,
            is_effect: d.is_effect,
            has_sidechain: d.has_sidechain,
            vendor: d.vendor.clone(),
            factory_presets: Vec::new(),
            params: Vec::new(),
        });
    }
    entries
}

/// Resolves a plug-in query (built-in alias, ID, or discovered third-party ID/name) to a [`ClapPluginConfig`].
pub fn resolve_plugin_config(
    query: &str,
    discovered: &[DiscoveredClapPlugin],
    prefer_instrument: Option<bool>,
) -> Result<ClapPluginConfig, String> {
    resolve_plugin_mount(query, discovered, prefer_instrument).map(|(cfg, _)| cfg)
}

pub(crate) fn resolve_plugin_mount(
    query: &str,
    discovered: &[DiscoveredClapPlugin],
    requested: Option<bool>,
) -> Result<(ClapPluginConfig, bool), String> {
    if query.trim().is_empty() {
        return Err("plug-in name must not be empty".into());
    }
    let role = |instrument: bool, effect: bool| match (requested, instrument, effect) {
        (Some(true), true, _) | (None, true, false) => Ok(true),
        (Some(false), _, true) | (None, false, true) => Ok(false),
        (None, true, true) => Err(format!(
            "plug-in {query:?} supports both roles; specify slot: instrument or effect"
        )),
        _ => Err(format!(
            "plug-in {query:?} does not support the requested slot"
        )),
    };
    if let Some(info) = find_builtin_info(query) {
        let instrument = role(builtin_instrument(info.id), !builtin_instrument(info.id))?;
        let state_blob = preset_state(info.id, &[]).unwrap_or_default().into();
        return Ok((
            ClapPluginConfig {
                bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
                plugin_id: info.id.to_owned(),
                plugin_name: info.name.to_owned(),
                bypassed: false,
                isolated: false,
                state_blob,
                sidechain_track_id: None,
                uid: 0,
            },
            instrument,
        ));
    }
    let needle = query.trim().to_ascii_lowercase();
    let mut found: Vec<_> = discovered
        .iter()
        .filter(|d| d.id.eq_ignore_ascii_case(query.trim()))
        .collect();
    if found.is_empty() {
        found = discovered
            .iter()
            .filter(|d| d.name.eq_ignore_ascii_case(query.trim()))
            .collect();
    }
    if found.is_empty() {
        found = discovered
            .iter()
            .filter(|d| d.name.to_ascii_lowercase().contains(&needle))
            .collect();
    }
    if found.len() > 1
        && let Some(inst) = requested
    {
        found.retain(|d| if inst { d.is_instrument } else { d.is_effect });
    }
    let found = match found.as_slice() {
        [one] => *one,
        [] => {
            return Err(format!(
                "plug-in {query:?} not found for requested role (call list_plugins)"
            ));
        }
        many => {
            return Err(format!(
                "ambiguous plug-in {query:?}: {}",
                many.iter()
                    .map(|d| d.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    };
    let instrument = role(found.is_instrument, found.is_effect)?;

    Ok((
        ClapPluginConfig {
            bundle_path: found.path.display().to_string(),
            plugin_id: found.id.clone(),
            plugin_name: found.name.clone(),
            bypassed: false,
            isolated: found.default_isolation(),
            state_blob: Vec::new().into(),
            sidechain_track_id: None,
            uid: 0,
        },
        instrument,
    ))
}

/// Applies a built-in factory preset by name (case-insensitive) while preserving any `ODX1` extra payload.
pub fn apply_builtin_preset(
    plugin_id: &str,
    preset_name: &str,
    existing_blob: &[u8],
) -> Result<Vec<u8>, String> {
    let presets = factory_presets_for(plugin_id);
    if presets.is_empty() {
        return Err(format!("no built-in factory presets for {plugin_id:?}"));
    }
    let preset = presets
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(preset_name.trim()))
        .ok_or_else(|| {
            let names: Vec<&str> = presets.iter().map(|p| p.name).collect();
            format!(
                "unknown preset {preset_name:?} for {plugin_id}; available: {}",
                names.join(", ")
            )
        })?;
    let raw = preset_state(plugin_id, preset.params)
        .ok_or_else(|| format!("failed to build preset {preset_name:?}"))?;
    Ok(merge_preset_state(existing_blob, &raw))
}

/// Parses parameter values out of an `ODP1` state blob.
#[must_use]
pub fn parse_odp1_values(blob: &[u8]) -> Vec<(u32, f64)> {
    if blob.len() < 8 || &blob[..4] != ODP1_MAGIC {
        return Vec::new();
    }
    let count = u32::from_le_bytes(blob[4..8].try_into().unwrap_or([0; 4])) as usize;
    let mut out = Vec::with_capacity(count.min(256));
    for i in 0..count {
        let offset = 8 + i * 12;
        if offset + 12 > blob.len() {
            break;
        }
        let id = u32::from_le_bytes(blob[offset..offset + 4].try_into().unwrap_or([0; 4]));
        let val = f64::from_le_bytes(blob[offset + 4..offset + 12].try_into().unwrap_or([0; 8]));
        out.push((id, val));
    }
    out
}

/// A built-in's saved state with one parameter's value replaced, or `None`
/// when the state doesn't hold that parameter.
pub(crate) fn with_odp1_value(blob: &[u8], param_id: u32, value: f64) -> Option<Vec<u8>> {
    let index = parse_odp1_values(blob)
        .iter()
        .position(|(id, _)| *id == param_id)?;
    let at = 8 + index * 12 + 4;
    let mut state = blob.to_vec();
    state[at..at + 8].copy_from_slice(&value.to_le_bytes());
    Some(state)
}

/// Returns parameter descriptors + current values for a built-in plug-in's saved `state_blob`.
#[must_use]
pub fn inspect_builtin_params(plugin_id: &str, state_blob: &[u8]) -> Option<Vec<ParamDto>> {
    let info = find_builtin_info(plugin_id)?;
    let saved = parse_odp1_values(state_blob);
    Some(
        info.params
            .iter()
            .map(|spec| {
                let value = saved
                    .iter()
                    .find(|(id, _)| *id == spec.id)
                    .map_or(spec.default, |(_, v)| *v);
                param_dto_from_spec(spec, value)
            })
            .collect(),
    )
}

/// GM channel 10 (zero-based 9) carries percussion, not pitches.
const GM_PERCUSSION_CHANNEL: u8 = 9;
/// The GM Player's "Drum Kit" switch.
const GM_DRUM_KIT_PARAM: u32 = 1;

/// A conservative metadata-based role for a real single-source one-shot
/// sampler. A root key is a trigger address, not a GM drum number. Do not
/// infer percussion from "Sampler", a bare filename, pitched/sliced
/// material, a disabled plug-in, or a drum-like track name alone.
pub(crate) fn sampled_drum_class(track: &daw_core::Track) -> Option<&'static str> {
    let cfg = track.clap_instrument.as_ref().filter(|cfg| {
        cfg.plugin_id == daw_plugins::SAMPLER_ID
            && !cfg.bypassed
            && daw_engine::clap_host::is_builtin_bundle(std::path::Path::new(&cfg.bundle_path))
    })?;
    if track.is_frozen()
        || !track.note_fx.is_empty()
        || !track.modulators.is_empty()
        || !track.param_automation.is_empty()
    {
        return None;
    }
    let source = daw_engine::sample_refs::sampler_unsliced_ref(&cfg.state_blob)?;
    if source.path.is_empty() {
        return None;
    }
    let params = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)?;
    let value = |id| params.iter().find(|p| p.id == id).map(|p| p.value);
    if value(5)? < 0.5 || value(4)? >= 0.5 {
        return None;
    }
    let root_value = value(0)?;
    if !(0.0..=127.0).contains(&root_value) {
        return None;
    }
    let root = root_value.round() as u8;
    let mut notes = track
        .clips
        .iter()
        .filter(|c| !c.muted)
        .flat_map(|c| &c.notes);
    let mut counted = 0;
    for note in notes.by_ref().take(4097) {
        if note.pitch != root {
            return None;
        }
        counted += 1;
    }
    if counted == 0 || counted > 4096 {
        return None;
    }
    fn class(text: &str, explicit_role: bool) -> Option<&'static str> {
        let words = text.to_ascii_lowercase();
        let mut found = None;
        let mut generic = false;
        for word in words.split(|c: char| !c.is_alphanumeric()) {
            let lane = match word {
                "kick" | "kicks" => "kick",
                "snare" | "snares" | "rim" => "snare",
                "clap" | "claps" => "clap",
                "hat" | "hats" | "hihat" | "hihats" => "hats",
                "cymbal" | "cymbals" | "crash" | "ride" => "cymbals",
                "tom" | "toms" => "toms",
                "shaker" | "wood" | "perc" | "percussion" | "bongo" | "conga" => {
                    generic = true;
                    continue;
                }
                "open" if explicit_role => {
                    generic = true;
                    continue;
                }
                _ => continue,
            };
            if found.is_some_and(|old| old != lane) {
                return None;
            }
            found = Some(lane);
        }
        found.or(generic.then_some("percussion"))
    }
    let role = track.folder.split('/').any(|p| {
        matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "drums" | "percussion" | "drum kit"
        )
    });
    let file = source.path.rsplit(['/', '\\']).next()?;
    let lane = class(file, role)?;
    let name_lane = class(&track.name, role);
    (role && name_lane.is_none_or(|name| name == lane) || name_lane == Some(lane)).then_some(lane)
}

/// Whether `track`'s instrument plays drums, so its note numbers name drum
/// sounds rather than pitches: OverDAW Drums, Drum Rack, the GM Player in
/// drum-kit mode, or a track that sends on GM percussion channel 10.
#[must_use]
pub fn is_drum_track(track: &daw_core::Track) -> bool {
    if track.midi_output_channel == GM_PERCUSSION_CHANNEL {
        return true;
    }
    let Some(cfg) = &track.clap_instrument else {
        return false;
    };
    match cfg.plugin_id.as_str() {
        daw_plugins::SAMPLER_ID => sampled_drum_class(track).is_some(),
        daw_plugins::DRUMS_ID | daw_plugins::DRUM_RACK_ID => true,
        GM_PLAYER_ID => inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
            .and_then(|params| params.into_iter().find(|p| p.id == GM_DRUM_KIT_PARAM))
            .is_some_and(|p| p.value >= 0.5),
        _ => false,
    }
}

/// Whether a note on a pitched track was recorded on GM percussion channel 10.
#[must_use]
pub fn is_drum_note(note: &daw_core::MidiNote) -> bool {
    note.channel == Some(GM_PERCUSSION_CHANNEL)
}

/// Resolves a map of `{ "param_name_or_id": f64 }` against a list of parameter descriptors.
pub fn resolve_param_updates(
    params: &[ParamDto],
    updates: &Map<String, Value>,
) -> Result<Vec<(u32, f64)>, String> {
    let mut resolved = Vec::with_capacity(updates.len());
    let mut selectors = std::collections::HashMap::with_capacity(updates.len());
    for (key, val) in updates {
        let num = val
            .as_f64()
            .ok_or_else(|| format!("parameter {key:?} value must be a number"))?;
        if !num.is_finite() {
            return Err(format!("parameter {key:?} value must be finite"));
        }
        let norm_key = normalize_param_key(key);
        if norm_key.is_empty() {
            return Err("parameter selector must contain a name or numeric ID".into());
        }
        let mut matches: Vec<_> = if let Ok(id) = key.trim().parse::<u32>() {
            params.iter().filter(|p| p.id == id).collect()
        } else {
            let mut matches: Vec<_> = params
                .iter()
                .filter(|p| p.name.eq_ignore_ascii_case(key.trim()))
                .collect();
            if matches.is_empty() {
                matches = params
                    .iter()
                    .filter(|p| normalize_param_key(&p.name) == norm_key)
                    .collect();
            }
            if matches.is_empty() {
                matches = params
                    .iter()
                    .filter(|p| normalize_param_key(&p.name).contains(&norm_key))
                    .collect();
            }
            matches
        };
        let spec = match matches.as_slice() {
            [one] => *one,
            many => {
                let ambiguous = !many.is_empty();
                if !ambiguous {
                    matches.extend(params.iter());
                }
                let choices = matches
                    .iter()
                    .map(|p| format!("{} ({})", p.name, p.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "{} parameter {key:?}; choices: {choices}",
                    if ambiguous { "ambiguous" } else { "unknown" }
                ));
            }
        };
        if spec.readonly {
            return Err(format!("parameter {:?} is read-only", spec.name));
        }
        if num < spec.min || num > spec.max {
            let hint = if spec.unit == "%" && num > spec.max && num <= 100.0 {
                format!("; use {:.4} for {num}%", num / 100.0)
            } else {
                String::new()
            };
            return Err(format!(
                "parameter {:?} expects {}..={} (got {num}{hint})",
                spec.name, spec.min, spec.max
            ));
        }
        if let Some(previous) = selectors.insert(spec.id, key) {
            return Err(format!(
                "Selectors {previous:?} and {key:?} resolve to the same parameter {:?} (ID {}); use just one",
                spec.name, spec.id
            ));
        }
        let final_val = if spec.stepped { num.round() } else { num };
        resolved.push((spec.id, final_val));
    }
    Ok(resolved)
}

/// Short FNV-1a 64-bit fingerprint for distinguishing inline PCM blobs with no path.
fn fnv1a_64(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Returns effective sample identity metadata for a built-in Sampler `state_blob`.
#[must_use]
pub fn inspect_builtin_sample(plugin_id: &str, state_blob: &[u8]) -> Option<Value> {
    if plugin_id != daw_plugins::SAMPLER_ID {
        return None;
    }
    if let Some(sample_ref) = daw_engine::sample_refs::sampler_sample_ref(state_blob) {
        let name = std::path::Path::new(&sample_ref.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&sample_ref.path)
            .to_owned();
        return Some(serde_json::json!({
            "kind": "file",
            "name": name,
            "path": sample_ref.path,
            "start_frame": sample_ref.start_frame,
            "frames": sample_ref.frames,
        }));
    }
    let odx1_pos = state_blob.windows(4).position(|w| w == b"ODX1")?;
    let payload = &state_blob[odx1_pos..];
    if payload.len() <= 8 {
        return None;
    }
    Some(serde_json::json!({
        "kind": "inline",
        "fingerprint": fnv1a_64(payload),
        "bytes": payload.len(),
    }))
}

/// Human-readable sample identity label for preview summaries.
#[must_use]
pub fn builtin_sample_label(plugin_id: &str, state_blob: &[u8]) -> Option<String> {
    let info = inspect_builtin_sample(plugin_id, state_blob)?;
    if info["kind"] == "file" {
        let name = info["name"].as_str().unwrap_or("sample");
        let start = info["start_frame"].as_u64().unwrap_or(0);
        let frames = info["frames"].as_u64().unwrap_or(0);
        if start > 0 || frames > 0 {
            Some(format!(
                "{name} [{start}..{}]",
                start.saturating_add(frames)
            ))
        } else {
            Some(name.to_owned())
        }
    } else {
        let fp = info["fingerprint"].as_str().unwrap_or("?");
        Some(format!("inline PCM ({})", &fp[..fp.len().min(8)]))
    }
}

/// Rebuilds a built-in `ODP1` state blob with `updates` merged over `existing_blob`, preserving `ODX1` payloads.
pub fn update_builtin_state_blob(
    plugin_id: &str,
    existing_blob: &[u8],
    updates: &[(u32, f64)],
) -> Option<Vec<u8>> {
    let info = find_builtin_info(plugin_id)?;
    let saved = parse_odp1_values(existing_blob);
    let merged: Vec<(u32, f64)> = info
        .params
        .iter()
        .map(|spec| {
            let cur = saved
                .iter()
                .find(|(id, _)| *id == spec.id)
                .map_or(spec.default, |(_, v)| *v);
            let next = updates
                .iter()
                .rev()
                .find(|(id, _)| *id == spec.id)
                .map_or(cur, |(_, v)| *v);
            (spec.id, next)
        })
        .collect();
    // Deduplicate/clamp via preset_state, then preserve any existing ODX1 extra payload.
    let raw = preset_state(plugin_id, &merged)?;
    Some(merge_preset_state(existing_blob, &raw))
}

fn normalize_param_key(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn param_dto_from_spec(spec: &ParamSpec, value: f64) -> ParamDto {
    let clamped = if value.is_finite() {
        value.clamp(spec.min, spec.max)
    } else {
        spec.default
    };
    let final_val = if spec.stepped {
        clamped.round()
    } else {
        clamped
    };
    let unit = match spec.unit {
        Unit::Percent => "%",
        Unit::Decibels => "dB",
        Unit::Hertz => "Hz",
        Unit::Milliseconds => "ms",
        Unit::Seconds => "s",
        Unit::Ratio => ":1",
        Unit::Multiplier => "x",
        Unit::Cents => "cents",
        Unit::GmProgram => "GM Program",
        Unit::DelayDivision => "division",
        Unit::Key | Unit::Plain => "",
    };
    let mut display = String::new();
    let _ = spec.format(final_val, &mut display);
    ParamDto {
        id: spec.id,
        name: spec.name.to_owned(),
        min: spec.min,
        max: spec.max,
        default: spec.default,
        value: final_val,
        stepped: spec.stepped,
        readonly: false,
        unit: unit.to_owned(),
        display,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_dual_role_requires_explicit_slot_and_wrong_role_is_rejected() {
        let plugin = |id: &str, name: &str, inst: bool, effect: bool| DiscoveredClapPlugin {
            path: "/test/plugin.clap".into(),
            id: id.into(),
            name: name.into(),
            vendor: None,
            version: None,
            description: None,
            features: vec![],
            is_instrument: inst,
            is_effect: effect,
            has_sidechain: false,
        };
        let list = [
            plugin("p.dual", "Dual Rack", true, true),
            plugin("p.echo", "Space Echo", false, true),
            plugin("p.synth", "Space Synth", true, false),
        ];
        assert!(resolve_plugin_mount("p.dual", &list, None).is_err());
        assert!(resolve_plugin_mount("p.dual", &list, Some(true)).unwrap().1);
        assert!(!resolve_plugin_mount("Space Echo", &list, None).unwrap().1);
        assert!(resolve_plugin_mount("Space Echo", &list, Some(true)).is_err());
        assert!(resolve_plugin_mount("Space", &list, None).is_err());
        assert!(resolve_plugin_mount("", &list, None).is_err());
    }
    #[test]
    fn resolves_builtin_aliases_presets_and_param_updates() {
        let cfg = resolve_plugin_config("drums", &[], Some(true)).unwrap();
        assert_eq!(cfg.plugin_id, daw_plugins::DRUMS_ID);

        let preset_blob =
            apply_builtin_preset(&cfg.plugin_id, "Punchy 808", &cfg.state_blob).unwrap();
        let params = inspect_builtin_params(&cfg.plugin_id, &preset_blob).unwrap();
        let kick_tune = params.iter().find(|p| p.name == "Kick Tune").unwrap();
        assert!((kick_tune.value - 42.0).abs() < 1e-6);

        let mut map = Map::new();
        map.insert("kick_tune".to_owned(), Value::from(48.0));
        map.insert("Drive".to_owned(), Value::from(0.5));
        let updates = resolve_param_updates(&params, &map).unwrap();
        let updated_blob =
            update_builtin_state_blob(&cfg.plugin_id, &preset_blob, &updates).unwrap();
        let after = inspect_builtin_params(&cfg.plugin_id, &updated_blob).unwrap();
        assert!((after.iter().find(|p| p.name == "Kick Tune").unwrap().value - 48.0).abs() < 1e-6);
        assert!((after.iter().find(|p| p.name == "Drive").unwrap().value - 0.5).abs() < 1e-6);
    }

    #[test]
    fn conflicting_param_aliases_cannot_resolve_the_same_id_twice() {
        let cfg = resolve_plugin_config("reverb", &[], Some(false)).unwrap();
        let params = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).unwrap();
        let mix = params.iter().find(|p| p.name == "Mix").unwrap();
        let mut updates = Map::new();
        updates.insert(mix.id.to_string(), Value::from(0.14));
        updates.insert("Mix".into(), Value::from(0.82));
        let err = resolve_param_updates(&params, &updates).unwrap_err();
        assert!(
            err.contains("same parameter") || err.contains("duplicate"),
            "{err}"
        );
        updates.remove("Mix");
        assert_eq!(
            resolve_param_updates(&params, &updates).unwrap(),
            vec![(mix.id, 0.14)]
        );
    }

    #[test]
    fn percent_params_format_and_reject_out_of_range() {
        let cfg = resolve_plugin_config("reverb", &[], Some(false)).unwrap();
        let params = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).unwrap();
        let mix = params.iter().find(|p| p.name == "Mix").unwrap();
        assert_eq!(mix.display, "30 %");
        let mut bad = Map::new();
        bad.insert("Mix".to_owned(), Value::from(25.0));
        let err = resolve_param_updates(&params, &bad).unwrap_err();
        assert!(err.contains("0..=1"), "{err}");
        assert!(err.contains("0.2500"), "{err}");
    }
}
