//! Plug-in state helpers: tail queries, state loading and parameter-value snapshots.

use super::*;

/// Queries the optional CLAP `tail` extension of a freshly activated (not yet
/// started) plug-in. Runs on the thread that owns `instance`, never on the
/// audio thread. Returns `0` without the extension and [`CLAP_INFINITE_TAIL`]
/// for infinite tails.
pub(super) fn query_tail_frames(
    instance: &mut PluginInstance<OverDawClapHost>,
    stopped: &mut StoppedPluginAudioProcessor<OverDawClapHost>,
) -> u32 {
    let Some(tail_ext) = instance.access_shared_handler(|h| h.tail.get().copied().flatten()) else {
        return 0;
    };
    let tail = tail_ext.get(&stopped.plugin_handle());
    // `to_raw` maps `Infinite` to `i32::MAX`; finite values are already below it.
    TailLength::to_raw(&tail).min(CLAP_INFINITE_TAIL)
}

pub(super) fn try_load_instance_state(
    instance: &mut PluginInstance<OverDawClapHost>,
    blob: &[u8],
) -> Result<(), ClapHostError> {
    let Some(state_ext) = instance.access_shared_handler(|h| h.state.get().copied().flatten())
    else {
        return replay_param_values(instance, blob);
    };
    let mut reader = Cursor::new(blob);
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut reader)
        .map_err(|err| ClapHostError::State(err.to_string()))
}

/// Header of the parameter-value snapshot saved for plug-ins without the CLAP `state`
/// extension: `ODPV`, then a little-endian `u32` count and `count` pairs of `u32` id and
/// `f64` value.
pub const PARAM_SNAPSHOT_MAGIC: &[u8; 4] = b"ODPV";

/// Captures every writable parameter so a plug-in without `state` still keeps its
/// settings across save, undo and reload. Empty without the `params` extension.
pub(super) fn snapshot_param_values(instance: &mut PluginInstance<OverDawClapHost>) -> Vec<u8> {
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Vec::new();
    };
    let handle = instance.plugin_handle();
    let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
    let mut info_buf = ParamInfoBuffer::new();
    let mut values = Vec::new();
    for idx in 0..count {
        let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
            continue;
        };
        if info.flags.contains(ParamInfoFlags::IS_READONLY) {
            continue;
        }
        if let Some(value) = params_ext.get_value(&handle, info.id)
            && value.is_finite()
        {
            values.push((info.id.get(), value));
        }
    }
    if values.is_empty() {
        return Vec::new();
    }
    let mut blob = Vec::with_capacity(8 + values.len() * 12);
    blob.extend_from_slice(PARAM_SNAPSHOT_MAGIC);
    blob.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for (id, value) in values {
        blob.extend_from_slice(&id.to_le_bytes());
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

/// Parses a [`PARAM_SNAPSHOT_MAGIC`] blob; `None` when it is not one or is truncated.
pub(super) fn parse_param_snapshot(blob: &[u8]) -> Option<Vec<(u32, f64)>> {
    let rest = blob.strip_prefix(PARAM_SNAPSHOT_MAGIC.as_slice())?;
    let (count, mut rest) = rest.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count);
    if count > MAX_PARAM_COUNT || rest.len() != count as usize * 12 {
        return None;
    }
    let mut values = Vec::with_capacity(count as usize);
    while let Some((id, tail)) = rest.split_first_chunk::<4>() {
        let (value, tail) = tail.split_first_chunk::<8>()?;
        values.push((u32::from_le_bytes(*id), f64::from_le_bytes(*value)));
        rest = tail;
    }
    Some(values)
}

/// Replays a parameter snapshot on a plug-in without the `state` extension. Blobs that
/// are not snapshots are ignored, as before, for plug-ins that have no way to load them.
pub(super) fn replay_param_values(
    instance: &mut PluginInstance<OverDawClapHost>,
    blob: &[u8],
) -> Result<(), ClapHostError> {
    let Some(values) = parse_param_snapshot(blob) else {
        return Ok(());
    };
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Ok(());
    };
    let mut events = EventBuffer::with_capacity(values.len());
    for (id, value) in values {
        if value.is_finite() {
            events.push(&ParamValueEvent::new(
                0,
                ClapId::new(id),
                Pckn::match_all(),
                value,
            ));
        }
    }
    let Some(mut handle) = instance.inactive_plugin_handle() else {
        return Err(ClapHostError::State(
            "parameter snapshot needs an inactive plug-in".into(),
        ));
    };
    params_ext.flush(&mut handle, &events.as_input(), &mut OutputEvents::void());
    Ok(())
}

/// Upper bound on parameters collected from a plug-in descriptor: a buggy
/// plug-in reporting a huge count must not panic the host by allocation.
pub(super) const MAX_PARAM_COUNT: u32 = 4096;

/// Captures (id, min, max, default, stepped) at activation for RT clamping.
/// Descriptors with non-finite or inverted ranges are skipped; the result
/// is sorted by id for binary search.
pub(super) fn collect_param_specs(
    instance: &mut PluginInstance<OverDawClapHost>,
) -> Vec<(u32, f64, f64, f64, bool)> {
    let Some(params_ext) = instance.access_shared_handler(|h| h.params.get().copied().flatten())
    else {
        return Vec::new();
    };
    let handle = instance.plugin_handle();
    let count = params_ext.count(&handle).min(MAX_PARAM_COUNT);
    let mut info_buf = ParamInfoBuffer::new();
    let mut specs = Vec::new();
    for idx in 0..count {
        let Some(info) = params_ext.get_info(&handle, idx, &mut info_buf) else {
            continue;
        };
        if !info.min_value.is_finite()
            || !info.max_value.is_finite()
            || info.min_value > info.max_value
        {
            continue;
        }
        let default = if info.default_value.is_finite() {
            info.default_value.clamp(info.min_value, info.max_value)
        } else {
            info.min_value
        };
        specs.push((
            info.id.get(),
            info.min_value,
            info.max_value,
            default,
            info.flags.contains(ParamInfoFlags::IS_STEPPED),
        ));
    }
    specs.sort_by_key(|(id, ..)| *id);
    specs.dedup_by_key(|(id, ..)| *id);
    specs
}
