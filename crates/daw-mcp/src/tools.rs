//! Backend-agnostic OverDAW MCP tool & resource engine.
//!
//! All musical mutations run through [`LiveHostBackend::mutate_project`] so the
//! live desktop app can wrap each tool call (or `batch` call) in a single
//! `UndoHistory` step and push targeted engine syncs.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daw_core::steps::{Hit, MAX_CHAIN, PITCHES, Pattern};
use daw_core::time::snap_tick_with_swing;
use daw_core::{
    AdsrParams, ClapPluginConfig, DecodedAudio, FilterParams, GridDivision, MASTER_BUS_ID,
    MAX_TRACK_EFFECTS, Project, TimeSignature, Track, TrackKind, Waveform, clamp_bpm,
};
use daw_engine::DiscoveredClapPlugin;
use daw_engine::clap_host::ClapPluginRole;
use daw_engine::sample_refs::{
    SampleRef, clear_pad, pad_metas, pad_sample_frames, pad_sample_ref, set_pad_sample_ref,
    update_pad_meta,
};
use daw_plugins::{
    DRUM_RACK_ID, DrumPadMeta, MAX_PAD_FRAMES, MAX_RACK_TOTAL_FRAMES, RACK_BASE_KEY,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::analysis::bounce_and_analyze_project;
use crate::music::{
    drum_lane_name, format_bar_beat_sixteenth, format_pitch, parse_duration, parse_pitch,
    parse_position, parse_step_grid, resolve_drum_lane, resolve_drum_rack_pad,
};
use crate::plugins::{
    ParamDto, apply_builtin_preset, build_plugin_catalog, inspect_builtin_params,
    resolve_param_updates, resolve_plugin_config, update_builtin_state_blob,
};

/// Engine subsystems invalidated by a project mutation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncHints {
    pub sequence: bool,
    pub audio: bool,
    pub tempo: bool,
    pub clap: bool,
    pub tracks: bool,
    pub modulation: bool,
}

impl SyncHints {
    pub const NONE: Self = Self {
        sequence: false,
        audio: false,
        tempo: false,
        clap: false,
        tracks: false,
        modulation: false,
    };

    pub const SEQUENCE: Self = Self {
        sequence: true,
        ..Self::NONE
    };

    pub const TRACKS: Self = Self {
        tracks: true,
        ..Self::NONE
    };

    pub const CLAP: Self = Self {
        clap: true,
        ..Self::NONE
    };

    pub const TEMPO: Self = Self {
        tempo: true,
        ..Self::NONE
    };

    pub fn merge(&mut self, other: Self) {
        self.sequence |= other.sequence;
        self.audio |= other.audio;
        self.tempo |= other.tempo;
        self.clap |= other.clap;
        self.tracks |= other.tracks;
        self.modulation |= other.modulation;
    }
}

/// Where the host's search for installed plug-ins stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginScanStatus {
    /// Nothing has been scanned this session: only built-ins are known.
    NotRun,
    Running,
    Done,
}

/// `list_plugins` returns at most this many entries unless asked for more.
const DEFAULT_PLUGIN_PAGE: usize = 100;
/// The most entries one `list_plugins` call returns.
const MAX_PLUGIN_PAGE: usize = 500;
/// `list_plugin_params` returns at most this many parameters unless asked:
/// a synth like Surge XT has hundreds.
const DEFAULT_PARAM_PAGE: usize = 100;
const MAX_PARAM_PAGE: usize = 2000;

/// `offset` and `limit` from a tool's arguments.
fn page_args(args: &Map<String, Value>, default_limit: usize, max_limit: usize) -> (usize, usize) {
    let read = |key: &str| {
        args.get(key)
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
    };
    (
        read("offset").unwrap_or(0),
        read("limit").unwrap_or(default_limit).clamp(1, max_limit),
    )
}

/// Live transport & telemetry state exposed by the host (GUI or headless test harness).
#[derive(Debug, Clone, Default, Serialize)]
pub struct HostRuntimeStatus {
    pub playing: bool,
    pub playhead_tick: u64,
    pub playhead_pos: String,
    pub metronome_enabled: bool,
    pub metronome_gain: f32,
    pub audio_online: bool,
    pub active_voices: u32,
    pub peak_left: f32,
    pub peak_right: f32,
    pub momentary_lufs: f32,
    pub short_term_lufs: f32,
    pub integrated_lufs: f32,
    pub dsp_load: f32,
    pub overruns: u64,
    pub track_peaks: Vec<TrackPeakDto>,
    pub pending_plugin_probes: Vec<String>,
    pub failed_plugins: Vec<String>,
    pub undo_depth: usize,
    pub redo_depth: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackPeakDto {
    pub track_id: u64,
    pub name: String,
    pub left: f32,
    pub right: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransportCommand {
    Play,
    Stop,
    Pause,
    TogglePlay,
    SeekTick(u64),
    SetLoopEnabled(bool),
    SetMetronome {
        enabled: Option<bool>,
        gain: Option<f32>,
    },
}

/// Boxed closure running inside a single undoable project mutation.
pub type ProjectMutation<'a> =
    Box<dyn FnOnce(&mut Project, &mut Option<(u64, Option<u64>)>) -> Result<Value, String> + 'a>;

/// Host abstraction implemented by `DawApp` (live GUI) and in-memory test harnesses.
pub trait LiveHostBackend {
    fn project(&self) -> &Project;
    fn discovered_plugins(&self) -> &[DiscoveredClapPlugin];
    /// Whether installed plug-ins have been scanned. Hosts that are handed
    /// their plug-in list up front report `Done`.
    fn plugin_scan_status(&self) -> PluginScanStatus {
        PluginScanStatus::Done
    }
    /// Starts a background scan for installed plug-ins. Returns false when
    /// the host cannot scan or one is already running.
    fn start_plugin_scan(&mut self) -> bool {
        false
    }
    fn selection(&self) -> (Option<u64>, Option<u64>);
    fn runtime_status(&self) -> HostRuntimeStatus;
    fn list_slot_params(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
    ) -> Result<Vec<ParamDto>, String>;
    fn set_live_params(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
        updates: &[(u32, f64)],
    ) -> Result<(), String>;
    fn mutate_project(
        &mut self,
        sync: SyncHints,
        label: &str,
        f: ProjectMutation<'_>,
    ) -> Result<Value, String>;
    fn run_transport(&mut self, cmd: TransportCommand) -> Result<Value, String>;
    fn undo(&mut self) -> Result<Value, String>;
    fn redo(&mut self) -> Result<Value, String>;
    fn project_path(&self) -> Option<&Path> {
        None
    }
    fn decode_sample_file(&mut self, path: &Path) -> Result<Arc<DecodedAudio>, String> {
        daw_engine::decode_audio_file(path)
            .map_err(|err| format!("failed to decode sample {}: {err}", path.display()))
    }
    fn search_samples(&self, args: &Map<String, Value>) -> Result<Value, String> {
        search_sample_library(&[], &[], &[], args)
    }
    fn bounce_and_analyze(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let path = self.project_path().map(Path::to_path_buf);
        bounce_and_analyze_project(self.project(), path.as_deref(), args)
    }
}

/// Executes an MCP tool call against `host`.
pub fn call_tool(
    host: &mut impl LiveHostBackend,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let args_obj = args
        .as_object()
        .ok_or_else(|| "tool arguments must be a JSON object".to_owned())?;
    match name {
        "get_session_overview" => Ok(build_session_overview(host)),
        "get_clip_detail" => get_clip_detail(host.project(), args_obj),
        "list_plugins" => Ok(list_plugins(host, args_obj)),
        "get_live_meters" => serde_json::to_value(host.runtime_status()).map_err(|e| e.to_string()),
        "list_plugin_params" => list_plugin_params(host, args_obj),
        "set_plugin_params" => set_plugin_params(host, args_obj),
        "search_samples" => host.search_samples(args_obj),
        "bounce_and_analyze" => host.bounce_and_analyze(args_obj),
        "transport" => handle_transport(host, args_obj),
        "undo" => host.undo(),
        "redo" => host.redo(),
        "batch" => handle_batch(host, args_obj),
        _ => {
            if !supports_batch_action(name) {
                return Err(format!("unknown tool {name:?}"));
            }
            let mut decoded_samples = HashMap::new();
            if name == "load_drum_rack_pad" {
                predecode_pad_sample(host, args_obj, &mut decoded_samples)?;
            }
            let sync = sync_for_action(name);
            let label = format!("Co-Producer: {name}");
            let name_owned = name.to_owned();
            let args_cloned = args_obj.clone();
            host.mutate_project(
                sync,
                &label,
                Box::new(move |project, focus| {
                    apply_project_action(
                        project,
                        &name_owned,
                        &args_cloned,
                        &[],
                        &decoded_samples,
                        focus,
                    )
                }),
            )
        }
    }
}

/// Executes an MCP tool call, supplying `discovered_plugins` for `create_track` and `mount_plugin`.
pub fn call_tool_with_discovery(
    host: &mut impl LiveHostBackend,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let args_obj = args
        .as_object()
        .ok_or_else(|| "tool arguments must be a JSON object".to_owned())?;
    match name {
        "create_track" | "mount_plugin" | "load_drum_rack_pad" => {
            let discovered = host.discovered_plugins().to_vec();
            let mut decoded_samples = HashMap::new();
            if name == "load_drum_rack_pad" {
                predecode_pad_sample(host, args_obj, &mut decoded_samples)?;
            }
            let sync = sync_for_action(name);
            let label = format!("Co-Producer: {name}");
            let name_owned = name.to_owned();
            let args_cloned = args_obj.clone();
            host.mutate_project(
                sync,
                &label,
                Box::new(move |project, focus| {
                    apply_project_action(
                        project,
                        &name_owned,
                        &args_cloned,
                        &discovered,
                        &decoded_samples,
                        focus,
                    )
                }),
            )
        }
        _ => call_tool(host, name, args),
    }
}

/// Reads an MCP resource URI (`overdaw://...`).
pub fn read_resource(host: &mut impl LiveHostBackend, uri: &str) -> Result<Value, String> {
    if uri == "overdaw://project/overview" {
        return Ok(build_session_overview(host));
    }
    if uri == "overdaw://catalog/plugins" {
        return Ok(list_plugins(host, &Map::new()));
    }
    if let Some(rest) = uri.strip_prefix("overdaw://tracks/") {
        if let Some((track_str, clip_str)) = rest.split_once("/clip/") {
            let mut map = Map::new();
            map.insert("track".to_owned(), Value::String(track_str.to_owned()));
            map.insert("clip".to_owned(), Value::String(clip_str.to_owned()));
            return get_clip_detail(host.project(), &map);
        }
        let track_id = resolve_track_id_str(host.project(), rest)?;
        let project = host.project();
        let meter = project.signature_map();
        let track = project
            .track(track_id)
            .ok_or_else(|| format!("track {track_id} not found"))?;
        return Ok(summarize_track(track, &meter));
    }
    Err(format!("unknown resource URI: {uri:?}"))
}

fn handle_batch(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let actions = args
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(|| "batch requires an `actions` array of {tool, args}".to_owned())?;
    if actions.is_empty() {
        return Err("batch `actions` array must not be empty".to_owned());
    }
    let mut combined_sync = SyncHints::NONE;
    let mut parsed_actions = Vec::with_capacity(actions.len());
    for (idx, item) in actions.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("batch action #{idx} must be an object"))?;
        let tool = obj
            .get("tool")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("batch action #{idx} is missing string `tool`"))?;
        let tool_args = obj
            .get("args")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if !supports_batch_action(tool) {
            return Err(format!("tool {tool:?} cannot run inside batch"));
        }
        combined_sync.merge(sync_for_action(tool));
        parsed_actions.push((tool.to_owned(), tool_args));
    }
    let discovered = host.discovered_plugins().to_vec();
    let mut decoded_samples = HashMap::new();
    for (tool, tool_args) in &parsed_actions {
        if tool == "load_drum_rack_pad" {
            predecode_pad_sample(host, tool_args, &mut decoded_samples)?;
        }
    }
    let label = args
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("Co-Producer: {s}"))
        .unwrap_or_else(|| format!("Co-Producer: batch ({} actions)", parsed_actions.len()));

    host.mutate_project(
        combined_sync,
        &label,
        Box::new(move |project, focus| {
            let mut results = Vec::with_capacity(parsed_actions.len());
            for (tool, tool_args) in &parsed_actions {
                let res = apply_project_action(
                    project,
                    tool,
                    tool_args,
                    &discovered,
                    &decoded_samples,
                    focus,
                )?;
                results.push(json!({ "tool": tool, "result": res }));
            }
            Ok(json!({
                "ok": true,
                "count": results.len(),
                "results": results,
            }))
        }),
    )
}

fn predecode_pad_sample(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
    decoded: &mut HashMap<String, Arc<DecodedAudio>>,
) -> Result<(), String> {
    if let Some(raw_path) = args
        .get("sample_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !decoded.contains_key(raw_path)
    {
        let audio = host.decode_sample_file(Path::new(raw_path))?;
        decoded.insert(raw_path.to_owned(), audio);
    }
    Ok(())
}

fn supports_batch_action(name: &str) -> bool {
    matches!(
        name,
        "create_track"
            | "set_track_mix"
            | "delete_track"
            | "mount_plugin"
            | "load_drum_rack_pad"
            | "set_plugin_params"
            | "set_sidechain"
            | "set_synth_patch"
            | "set_tempo_meter_loop"
            | "upsert_drum_pattern"
            | "write_midi_notes"
            | "edit_midi_notes"
            | "quantize_notes"
            | "transform_notes"
    )
}

fn sync_for_action(name: &str) -> SyncHints {
    match name {
        "create_track" | "set_track_mix" | "delete_track" | "set_synth_patch" => SyncHints::TRACKS,
        "mount_plugin" | "set_plugin_params" | "set_sidechain" => SyncHints {
            clap: true,
            sequence: true,
            modulation: true,
            ..SyncHints::NONE
        },
        "load_drum_rack_pad" => SyncHints {
            clap: true,
            sequence: true,
            ..SyncHints::NONE
        },
        "set_tempo_meter_loop" => SyncHints {
            tempo: true,
            tracks: true,
            ..SyncHints::NONE
        },
        "upsert_drum_pattern"
        | "write_midi_notes"
        | "edit_midi_notes"
        | "quantize_notes"
        | "transform_notes" => SyncHints::SEQUENCE,
        _ => SyncHints::NONE,
    }
}

fn apply_project_action(
    project: &mut Project,
    name: &str,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
    decoded_samples: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    match name {
        "create_track" => action_create_track(project, args, discovered, focus),
        "set_track_mix" => action_set_track_mix(project, args, focus),
        "delete_track" => action_delete_track(project, args),
        "mount_plugin" => action_mount_plugin(project, args, discovered, focus),
        "load_drum_rack_pad" => action_load_drum_rack_pad(project, args, decoded_samples, focus),
        "set_plugin_params" => action_set_plugin_params_in_project(project, args),
        "set_sidechain" => action_set_sidechain(project, args),
        "set_synth_patch" => action_set_synth_patch(project, args, focus),
        "set_tempo_meter_loop" => action_set_tempo_meter_loop(project, args),
        "upsert_drum_pattern" => action_upsert_drum_pattern(project, args, focus),
        "write_midi_notes" => action_write_midi_notes(project, args, focus),
        "edit_midi_notes" => action_edit_midi_notes(project, args, focus),
        "quantize_notes" => action_quantize_notes(project, args, focus),
        "transform_notes" => action_transform_notes(project, args, focus),
        _ => Err(format!("unknown tool {name:?}")),
    }
}

fn build_session_overview(host: &impl LiveHostBackend) -> Value {
    let project = host.project();
    let meter = project.signature_map();
    let runtime = host.runtime_status();
    let (sel_track, sel_clip) = host.selection();
    let tracks: Vec<Value> = project
        .tracks
        .iter()
        .map(|t| summarize_track(t, &meter))
        .collect();
    let markers: Vec<Value> = project
        .markers
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "name": m.name,
                "tick": m.tick,
                "pos": meter.position(m.tick).to_string(),
            })
        })
        .collect();

    json!({
        "project_name": project.name,
        "bpm": project.transport.bpm,
        "time_signature": format!(
            "{}/{}",
            project.transport.time_signature.numerator,
            project.transport.time_signature.denominator
        ),
        "ppq": daw_core::PPQ,
        "loop_region": {
            "enabled": project.transport.loop_region.enabled,
            "start_tick": project.transport.loop_region.start_tick,
            "end_tick": project.transport.loop_region.end_tick,
            "start_pos": meter.position(project.transport.loop_region.start_tick).to_string(),
            "end_pos": meter.position(project.transport.loop_region.end_tick).to_string(),
        },
        "master": {
            "volume": project.master_volume,
            "mono": project.master_mono,
            "effects": project.master_effects.iter().enumerate().map(|(idx, cfg)| json!({
                "effect_index": idx,
                "plugin_id": cfg.plugin_id,
                "name": cfg.plugin_name,
                "bypassed": cfg.bypassed,
            })).collect::<Vec<_>>(),
        },
        "selection": {
            "track_id": sel_track,
            "clip_id": sel_clip,
        },
        "runtime": runtime,
        "warnings": session_warnings(&runtime),
        "markers": markers,
        "tracks": tracks,
    })
}

fn session_warnings(runtime: &HostRuntimeStatus) -> Vec<String> {
    let mut warnings = Vec::new();
    if !runtime.audio_online {
        warnings.push(
            "Audio engine is offline; transport playback will not advance until an audio device starts (project edits and offline bounce_and_analyze still work)."
                .to_owned(),
        );
    }
    if !runtime.failed_plugins.is_empty() {
        warnings.push(format!(
            "Plug-ins failed to mount: {}",
            runtime.failed_plugins.join(", ")
        ));
    }
    if !runtime.pending_plugin_probes.is_empty() {
        warnings.push(format!(
            "Out-of-process plug-in probes still running: {}",
            runtime.pending_plugin_probes.join(", ")
        ));
    }
    warnings
}

fn summarize_track(track: &Track, meter: &daw_core::SignatureMap) -> Value {
    let clips: Vec<Value> = track
        .clips
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "start_tick": c.start_tick,
                "length_ticks": c.length_ticks,
                "start_pos": meter.position(c.start_tick).to_string(),
                "end_pos": meter.position(c.start_tick.saturating_add(c.length_ticks)).to_string(),
                "note_count": c.notes.len(),
                "has_pattern": c.pattern.is_some(),
                "looped": c.looped,
                "loop_length_ticks": c.loop_length_ticks,
                "muted": c.muted,
            })
        })
        .collect();
    let audio_clips: Vec<Value> = track
        .audio_clips
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "file_path": c.file_path,
                "start_tick": c.start_tick,
                "length_ticks": c.length_ticks,
                "gain": c.gain,
                "looped": c.looped,
                "muted": c.muted,
            })
        })
        .collect();
    json!({
        "id": track.id,
        "name": track.name,
        "kind": track.kind.label(),
        "folder": track.folder,
        "volume": track.volume,
        "pan": track.pan,
        "muted": track.muted,
        "solo": track.solo,
        "frozen": track.is_frozen(),
        "output_bus": track.output_bus,
        "sends": track.sends.iter().map(|s| json!({
            "return_id": s.return_id,
            "level": s.level,
            "pre_fader": s.pre_fader,
        })).collect::<Vec<_>>(),
        "instrument": track.clap_instrument.as_ref().map(|cfg| json!({
            "plugin_id": cfg.plugin_id,
            "name": cfg.plugin_name,
            "bypassed": cfg.bypassed,
        })),
        "builtin_synth": {
            "waveform": track.patch.waveform.label(),
            "gain": track.patch.gain,
            "filter_enabled": track.filter.enabled,
            "filter_cutoff_hz": track.filter.cutoff_hz,
        },
        "effects": track.clap_effects.iter().enumerate().map(|(idx, cfg)| json!({
            "effect_index": idx,
            "plugin_id": cfg.plugin_id,
            "name": cfg.plugin_name,
            "bypassed": cfg.bypassed,
            "sidechain_track_id": cfg.sidechain_track_id,
        })).collect::<Vec<_>>(),
        "midi_clips": clips,
        "audio_clips": audio_clips,
    })
}

fn get_clip_detail(project: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let track = project
        .track(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    let clip_id = resolve_clip_id(track, args)?;
    let clip = track
        .clips
        .iter()
        .find(|c| c.id == clip_id)
        .ok_or_else(|| format!("MIDI clip {clip_id} not found on track {}", track.name))?;
    let meter = clip_signature_map(project, clip.start_tick);

    let pattern_json = clip.pattern.as_ref().map(|pat| {
        let mut variations = serde_json::Map::new();
        for bank in 0..4_u8 {
            let mut lanes = serde_json::Map::new();
            for lane in 0..16_u8 {
                let has_any = (0..pat.length).any(|step| pat.hit(bank, lane, step).is_some());
                if has_any {
                    lanes.insert(
                        drum_lane_name(usize::from(lane)).to_owned(),
                        Value::String(crate::music::format_step_grid(pat, bank, lane)),
                    );
                }
            }
            if !lanes.is_empty() {
                variations.insert(
                    ["A", "B", "C", "D"][usize::from(bank)].to_owned(),
                    Value::Object(lanes),
                );
            }
        }
        // Grids show where hits sit on the 16th grid; `timing` lists the
        // hits the user or agent moved off it, in ticks (negative is early).
        let mut timing = serde_json::Map::new();
        for bank in 0..4_u8 {
            let mut lanes = serde_json::Map::new();
            for lane in 0..16_u8 {
                let moved: serde_json::Map<String, Value> = (0..pat.length)
                    .filter_map(|step| {
                        let nudge = pat.hit(bank, lane, step)?.nudge;
                        (nudge != 0).then(|| (step.to_string(), Value::from(nudge)))
                    })
                    .collect();
                if !moved.is_empty() {
                    lanes.insert(
                        drum_lane_name(usize::from(lane)).to_owned(),
                        Value::Object(moved),
                    );
                }
            }
            if !lanes.is_empty() {
                timing.insert(
                    ["A", "B", "C", "D"][usize::from(bank)].to_owned(),
                    Value::Object(lanes),
                );
            }
        }
        json!({
            "length": pat.length,
            "ticks_per_step": daw_core::steps::TICKS,
            "max_nudge_ticks": daw_core::steps::MAX_NUDGE,
            "timing": timing,
            "solo_variation": pat.solo,
            "chain": pat.chain,
            "seed": pat.seed,
            "swing": pat.swing,
            "in_sync": clip.pattern_in_sync(),
            "variations": variations,
        })
    });

    let notes: Vec<Value> = clip
        .notes
        .iter()
        .map(|n| {
            json!({
                "id": n.id,
                "pitch": n.pitch,
                "note": format_pitch(n.pitch),
                "velocity": n.velocity,
                "start_tick": n.start_tick,
                "duration_ticks": n.duration_ticks,
                "local_pos": meter.position(n.start_tick).to_string(),
                "local_bar_beat": format_bar_beat_sixteenth(n.start_tick, &meter),
            })
        })
        .collect();

    Ok(json!({
        "track_id": track.id,
        "track_name": track.name,
        "clip_id": clip.id,
        "clip_name": clip.name,
        "start_tick": clip.start_tick,
        "length_ticks": clip.length_ticks,
        "looped": clip.looped,
        "loop_length_ticks": clip.loop_length_ticks,
        "muted": clip.muted,
        "pattern": pattern_json,
        "notes": notes,
    }))
}

fn list_plugins(host: &mut impl LiveHostBackend, args: &Map<String, Value>) -> Value {
    // An agent's first look at the catalog starts the scan a person would
    // otherwise have to start from the UI; `rescan` repeats it.
    let rescan = args.get("rescan").and_then(Value::as_bool).unwrap_or(false);
    let mut status = host.plugin_scan_status();
    if (rescan || status == PluginScanStatus::NotRun)
        && status != PluginScanStatus::Running
        && host.start_plugin_scan()
    {
        status = PluginScanStatus::Running;
    }
    let format_filter = args
        .get("format")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let (offset, limit) = page_args(args, DEFAULT_PLUGIN_PAGE, MAX_PLUGIN_PAGE);
    let kind_filter = args
        .get("kind")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let query_filter = args
        .get("query")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let include_params = args
        .get("include_params")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let catalog: Vec<_> = build_plugin_catalog(host.discovered_plugins())
        .into_iter()
        .filter(|entry| match kind_filter.as_deref() {
            Some("instrument") => entry.is_instrument,
            Some("effect") => entry.is_effect,
            _ => true,
        })
        .filter(|entry| match query_filter.as_deref() {
            Some(q) if !q.is_empty() => {
                entry.name.to_ascii_lowercase().contains(q)
                    || entry.plugin_id.to_ascii_lowercase().contains(q)
            }
            _ => true,
        })
        .filter(|entry| match format_filter.as_deref() {
            Some(format) if !format.is_empty() && format != "all" => {
                entry.format.eq_ignore_ascii_case(format)
            }
            _ => true,
        })
        .collect();
    let total = catalog.len();
    let plugins: Vec<_> = catalog
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|mut entry| {
            if !include_params {
                entry.params.clear();
            }
            entry
        })
        .collect();
    let mut out = json!({
        "count": total,
        "offset": offset,
        "returned": plugins.len(),
        "plugins": plugins,
        "scan": match status {
            PluginScanStatus::NotRun => "not_run",
            PluginScanStatus::Running => "running",
            PluginScanStatus::Done => "done",
        },
    });
    if offset + limit < total {
        out["next_offset"] = json!(offset + limit);
    }
    if status != PluginScanStatus::Done {
        out["note"] = json!(
            "Installed plug-ins are still being scanned; only those found so far are listed. \
             Call list_plugins again in a few seconds."
        );
    }
    out
}

fn list_plugin_params(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let (track_id, role) = resolve_target_slot(host.project(), args)?;
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let (offset, limit) = page_args(args, DEFAULT_PARAM_PAGE, MAX_PARAM_PAGE);
    let matching: Vec<ParamDto> = host
        .list_slot_params(track_id, role)?
        .into_iter()
        .filter(|param| {
            query
                .as_deref()
                .is_none_or(|q| param.name.to_ascii_lowercase().contains(q))
        })
        .collect();
    let total = matching.len();
    let params: Vec<ParamDto> = matching.into_iter().skip(offset).take(limit).collect();
    let mut out = json!({
        "track_id": track_id,
        "role": role_label(role),
        "count": total,
        "offset": offset,
        "returned": params.len(),
        "params": params,
    });
    if offset + limit < total {
        out["next_offset"] = json!(offset + limit);
    }
    Ok(out)
}

fn set_plugin_params(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let (track_id, role) = resolve_target_slot(host.project(), args)?;
    let updates_obj = args
        .get("params")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            "set_plugin_params requires a `params` object mapping name or ID -> number".to_owned()
        })?;
    let current_params = host.list_slot_params(track_id, role)?;
    let resolved = resolve_param_updates(&current_params, updates_obj)?;
    host.set_live_params(track_id, role, &resolved)?;
    // Only the parameters this call changed: echoing a whole synth's table
    // back after every knob move would cost an agent hundreds of KiB.
    let after = host.list_slot_params(track_id, role)?;
    let params: Vec<ParamDto> = resolved
        .iter()
        .filter_map(|&(target_id, target_val)| {
            let mut dto = after.iter().find(|p| p.id == target_id)?.clone();
            if (dto.value - target_val).abs() > 1e-6 {
                // The plug-in has not reported the new value back yet.
                dto.value = target_val;
                dto.display = format!("{target_val:.4}");
            }
            Some(dto)
        })
        .collect();
    Ok(json!({
        "track_id": track_id,
        "role": role_label(role),
        "updated": resolved.iter().map(|(id, val)| json!({ "id": id, "value": val })).collect::<Vec<_>>(),
        "params": params,
    }))
}

fn handle_transport(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if let Some(action) = args.get("action").and_then(Value::as_str) {
        let cmd = match action.trim().to_ascii_lowercase().as_str() {
            "play" => TransportCommand::Play,
            "stop" => TransportCommand::Stop,
            "pause" => TransportCommand::Pause,
            "toggle" | "toggle_play" => TransportCommand::TogglePlay,
            "seek" => {
                let pos = args
                    .get("position")
                    .ok_or_else(|| "transport action \"seek\" requires `position`".to_owned())?;
                let tick = parse_position(pos, &host.project().signature_map())?;
                TransportCommand::SeekTick(tick)
            }
            other => return Err(format!("unknown transport action {other:?}")),
        };
        return host.run_transport(cmd);
    }
    if let Some(pos) = args.get("position") {
        let tick = parse_position(pos, &host.project().signature_map())?;
        return host.run_transport(TransportCommand::SeekTick(tick));
    }
    if let Some(loop_enabled) = args.get("loop_enabled").and_then(Value::as_bool) {
        return host.run_transport(TransportCommand::SetLoopEnabled(loop_enabled));
    }
    if args.contains_key("metronome_enabled") || args.contains_key("metronome_gain") {
        return host.run_transport(TransportCommand::SetMetronome {
            enabled: args.get("metronome_enabled").and_then(Value::as_bool),
            gain: args
                .get("metronome_gain")
                .and_then(Value::as_f64)
                .map(|g| g as f32),
        });
    }
    Err("transport requires `action` (\"play\"|\"stop\"|\"pause\"|\"toggle\"|\"seek\"), `position`, `loop_enabled`, or `metronome_enabled`".to_owned())
}

fn action_create_track(
    project: &mut Project,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Track {}", project.tracks.len() + 1));
    let kind_str = args
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("instrument")
        .trim()
        .to_ascii_lowercase();

    let track_id = match kind_str.as_str() {
        "instrument" | "midi" | "audio" => project
            .add_track(&name)
            .ok_or_else(|| "maximum track limit reached".to_owned())?,
        "group" | "bus" => project
            .add_group_track(&name)
            .ok_or_else(|| "maximum group or track limit reached".to_owned())?,
        "return" | "send" => project
            .add_return_track(&name)
            .ok_or_else(|| "maximum return or track limit reached".to_owned())?,
        other => {
            return Err(format!(
                "unknown track kind {other:?}; use instrument, group, or return"
            ));
        }
    };

    if let Some(folder) = args.get("folder").and_then(Value::as_str) {
        project.track_mut(track_id).unwrap().folder = folder.trim().to_owned();
    }
    if let Some(vol) = args.get("volume").and_then(Value::as_f64) {
        project.track_mut(track_id).unwrap().volume = (vol as f32).clamp(0.0, 1.5);
    }
    if let Some(pan) = args.get("pan").and_then(Value::as_f64) {
        project.track_mut(track_id).unwrap().pan = (pan as f32).clamp(-1.0, 1.0);
    }
    if let Some(bus_val) = args.get("output_bus") {
        let bus_id = if bus_val.is_null() {
            None
        } else {
            Some(resolve_track_id_value(project, bus_val)?)
        };
        if !project.set_output_bus(track_id, bus_id) && bus_id.is_some() {
            return Err("invalid output_bus target (must be an existing group/return without creating a routing cycle)".to_owned());
        }
    }

    if let Some(plugin_query) = args.get("plugin").and_then(Value::as_str) {
        let prefer_inst = matches!(kind_str.as_str(), "instrument" | "midi" | "audio");
        let mut cfg = resolve_plugin_config(plugin_query, discovered, Some(prefer_inst))?;
        if let Some(preset) = args.get("preset").and_then(Value::as_str) {
            cfg.state_blob = apply_builtin_preset(&cfg.plugin_id, preset, &cfg.state_blob)?.into();
        }
        if let Some(params_obj) = args.get("params").and_then(Value::as_object) {
            let specs = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
                .ok_or_else(|| "inline params during create_track are only supported on built-in plug-ins; mount first then call set_plugin_params".to_owned())?;
            let resolved = resolve_param_updates(&specs, params_obj)?;
            cfg.state_blob = update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &resolved)
                .unwrap_or_else(|| cfg.state_blob.to_vec())
                .into();
        }
        let track = project.track_mut(track_id).unwrap();
        if track.is_return() || track.is_group() || !prefer_inst {
            track.clap_effects.push(cfg);
        } else {
            track.clap_instrument = Some(cfg);
        }
    }

    if let Some(patch_obj) = args.get("synth_patch").and_then(Value::as_object) {
        apply_synth_patch_map(project.track_mut(track_id).unwrap(), patch_obj)?;
    }

    project.normalize_derived_state();
    *focus = Some((track_id, None));
    let t = project.track(track_id).unwrap();
    Ok(summarize_track(t, &project.signature_map()))
}

fn action_set_track_mix(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let is_master = args
        .get("track")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("master"))
        || args.get("track_id").and_then(Value::as_u64) == Some(MASTER_BUS_ID);
    let track_id = if is_master {
        if let Some(vol) = args.get("volume").and_then(Value::as_f64) {
            project.master_volume = (vol as f32).clamp(0.0, 1.5);
        }
        if let Some(mono) = args.get("mono").and_then(Value::as_bool) {
            project.master_mono = mono;
        }
        return Ok(json!({
            "track_id": "master",
            "volume": project.master_volume,
            "mono": project.master_mono,
        }));
    } else {
        resolve_track_id(project, args, "track")?
    };

    if let Some(new_name) = args.get("name").and_then(Value::as_str) {
        project.rename_track(track_id, new_name);
    }
    if let Some(bus_val) = args.get("output_bus") {
        let bus_id = if bus_val.is_null() {
            None
        } else {
            Some(resolve_track_id_value(project, bus_val)?)
        };
        if !project.set_output_bus(track_id, bus_id) {
            // Only fail if caller attempted to point at a non-empty invalid bus that differs.
            if bus_id.is_some() && project.track(track_id).and_then(|t| t.output_bus) != bus_id {
                return Err("invalid output_bus target".to_owned());
            }
        }
    }
    if args
        .get("clear_sends")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && let Some(track) = project.track_mut(track_id)
    {
        track.sends.clear();
    }
    if let Some(sends) = args.get("sends").and_then(Value::as_array) {
        for send in sends {
            let obj = send
                .as_object()
                .ok_or_else(|| "each send entry must be {return, level, pre_fader?}".to_owned())?;
            let ret_val = obj
                .get("return")
                .or_else(|| obj.get("return_id"))
                .ok_or_else(|| "send entry requires `return` (id or name)".to_owned())?;
            let return_id = resolve_track_id_value(project, ret_val)?;
            let level = obj
                .get("level")
                .and_then(Value::as_f64)
                .ok_or_else(|| "send entry requires numeric `level` (0.0..=1.0)".to_owned())?;
            if !project.set_send_level(track_id, return_id, level as f32) {
                return Err(format!(
                    "could not set send from track {track_id} to return {return_id}"
                ));
            }
            if let Some(pre) = obj.get("pre_fader").and_then(Value::as_bool) {
                project.set_send_pre_fader(track_id, return_id, pre);
            }
        }
    }
    let track = project
        .track_mut(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    if let Some(vol) = args.get("volume").and_then(Value::as_f64) {
        track.volume = (vol as f32).clamp(0.0, 1.5);
    }
    if let Some(pan) = args.get("pan").and_then(Value::as_f64) {
        track.pan = (pan as f32).clamp(-1.0, 1.0);
    }
    if let Some(muted) = args.get("muted").and_then(Value::as_bool) {
        track.muted = muted;
    }
    if let Some(solo) = args.get("solo").and_then(Value::as_bool)
        && !track.is_return()
    {
        track.solo = solo;
    }
    if let Some(width) = args.get("stereo_width").and_then(Value::as_f64) {
        track.stereo_width = (width as f32).clamp(0.0, 2.0);
    }
    if let Some(trim) = args.get("input_trim_db").and_then(Value::as_f64) {
        track.input_trim_db = (trim as f32).clamp(-24.0, 24.0);
    }
    if let Some(folder) = args.get("folder").and_then(Value::as_str) {
        track.folder = folder.trim().to_owned();
    }
    *focus = Some((track_id, None));
    let t = project.track(track_id).unwrap();
    Ok(summarize_track(t, &project.signature_map()))
}

fn action_delete_track(project: &mut Project, args: &Map<String, Value>) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    if !project.delete_track(track_id) {
        return Err(
            "cannot delete track (not found or it is the last instrument track)".to_owned(),
        );
    }
    Ok(json!({ "deleted_track_id": track_id }))
}

fn action_mount_plugin(
    project: &mut Project,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let is_master = args
        .get("track")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("master"))
        || args.get("track_id").and_then(Value::as_u64) == Some(MASTER_BUS_ID);
    let track_id = if is_master {
        MASTER_BUS_ID
    } else {
        resolve_track_id(project, args, "track")?
    };

    let slot_str = args
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(if is_master { "effect" } else { "instrument" })
        .trim()
        .to_ascii_lowercase();
    let plugin_query = args.get("plugin").and_then(Value::as_str).ok_or_else(|| {
        "mount_plugin requires `plugin` (ID, alias like \"drums\", or scanned name)".to_owned()
    })?;
    let prefer_inst = matches!(slot_str.as_str(), "instrument" | "inst");
    let mut cfg = resolve_plugin_config(plugin_query, discovered, Some(prefer_inst))?;
    if let Some(preset) = args.get("preset").and_then(Value::as_str) {
        cfg.state_blob = apply_builtin_preset(&cfg.plugin_id, preset, &cfg.state_blob)?.into();
    }
    if let Some(params_obj) = args.get("params").and_then(Value::as_object) {
        let specs = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
            .ok_or_else(|| "inline params on mount_plugin require a built-in plug-in; mount first then call set_plugin_params".to_owned())?;
        let resolved = resolve_param_updates(&specs, params_obj)?;
        cfg.state_blob = update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &resolved)
            .unwrap_or_else(|| cfg.state_blob.to_vec())
            .into();
    }
    if let Some(bypassed) = args.get("bypassed").and_then(Value::as_bool) {
        cfg.bypassed = bypassed;
    }
    if let Some(sc_val) = args.get("sidechain_source") {
        let sc_id = resolve_track_id_value(project, sc_val)?;
        if sc_id != track_id {
            cfg.sidechain_track_id = Some(sc_id);
        }
    }

    let effect_index_arg = args
        .get("effect_index")
        .and_then(Value::as_u64)
        .map(|i| i as usize);

    let mounted_slot_name: String;
    if is_master {
        if prefer_inst {
            return Err("master bus has no instrument slot; use slot: \"effect\"".to_owned());
        }
        let idx = match effect_index_arg {
            Some(i) if i < project.master_effects.len() => {
                project.master_effects[i] = cfg.clone();
                i
            }
            _ => {
                if project.master_effects.len() >= MAX_TRACK_EFFECTS {
                    return Err(format!(
                        "master bus already has max {MAX_TRACK_EFFECTS} effects"
                    ));
                }
                project.master_effects.push(cfg.clone());
                project.master_effects.len() - 1
            }
        };
        mounted_slot_name = format!("effect:{idx}");
    } else {
        let track = project
            .track_mut(track_id)
            .ok_or_else(|| format!("track {track_id} not found"))?;
        if track.is_frozen() {
            return Err("cannot mount plug-ins on a frozen track".to_owned());
        }
        if prefer_inst {
            if track.kind != TrackKind::Instrument {
                return Err(
                    "only Instrument tracks have an instrument slot; use slot: \"effect\""
                        .to_owned(),
                );
            }
            track.clap_instrument = Some(cfg.clone());
            mounted_slot_name = "instrument".to_owned();
        } else {
            let idx = match effect_index_arg {
                Some(i) if i < track.clap_effects.len() => {
                    track.clap_effects[i] = cfg.clone();
                    i
                }
                _ => {
                    if track.clap_effects.len() >= MAX_TRACK_EFFECTS {
                        return Err(format!("track already has max {MAX_TRACK_EFFECTS} effects"));
                    }
                    track.clap_effects.push(cfg.clone());
                    track.clap_effects.len() - 1
                }
            };
            mounted_slot_name = format!("effect:{idx}");
        }
        *focus = Some((track_id, None));
    }

    project.normalize_derived_state();
    Ok(json!({
        "track_id": if is_master { Value::String("master".to_owned()) } else { Value::from(track_id) },
        "slot": mounted_slot_name,
        "plugin_id": cfg.plugin_id,
        "plugin_name": cfg.plugin_name,
    }))
}

fn action_set_plugin_params_in_project(
    project: &mut Project,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let (track_id, role) = resolve_target_slot(project, args)?;
    let updates_obj = args
        .get("params")
        .and_then(Value::as_object)
        .ok_or_else(|| "set_plugin_params requires `params`".to_owned())?;
    let cfg = project_slot_mut(project, track_id, role)
        .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
    let current = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
        .ok_or_else(|| "batch parameter edits currently only support built-in plug-ins; call set_plugin_params directly for third-party plug-ins".to_owned())?;
    let resolved = resolve_param_updates(&current, updates_obj)?;
    let new_blob = update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &resolved)
        .ok_or_else(|| "failed to encode built-in plug-in parameters".to_owned())?;
    cfg.state_blob = new_blob.into();
    Ok(json!({
        "track_id": track_id,
        "role": role_label(role),
        "updated": resolved.iter().map(|(id, val)| json!({ "id": id, "value": val })).collect::<Vec<_>>(),
    }))
}

fn action_set_sidechain(project: &mut Project, args: &Map<String, Value>) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let effect_index = args
        .get("effect_index")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let source_id = match args
        .get("source_track")
        .or_else(|| args.get("source_track_id"))
    {
        Some(v) if !v.is_null() => {
            let sid = resolve_track_id_value(project, v)?;
            if sid == track_id {
                return Err("sidechain source_track cannot be the same track".to_owned());
            }
            Some(sid)
        }
        _ => None,
    };
    let track = project
        .track_mut(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    let cfg = track
        .clap_effects
        .get_mut(effect_index)
        .ok_or_else(|| format!("no insert effect at index {effect_index}"))?;
    cfg.sidechain_track_id = source_id;
    Ok(json!({
        "track_id": track_id,
        "effect_index": effect_index,
        "plugin_id": cfg.plugin_id,
        "sidechain_track_id": cfg.sidechain_track_id,
    }))
}

fn action_set_synth_patch(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let track = project
        .track_mut(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    apply_synth_patch_map(track, args)?;
    *focus = Some((track_id, None));
    Ok(json!({
        "track_id": track_id,
        "waveform": track.patch.waveform.label(),
        "gain": track.patch.gain,
        "adsr": track.patch.adsr,
        "filter": track.filter,
    }))
}

fn apply_synth_patch_map(track: &mut Track, args: &Map<String, Value>) -> Result<(), String> {
    if let Some(wave) = args.get("waveform").and_then(Value::as_str) {
        track.patch.waveform = match wave.trim().to_ascii_lowercase().as_str() {
            "sine" => Waveform::Sine,
            "saw" | "sawtooth" => Waveform::Saw,
            "square" => Waveform::Square,
            other => {
                return Err(format!(
                    "unknown waveform {other:?}; use sine, saw, or square"
                ));
            }
        };
    }
    if let Some(gain) = args.get("gain").and_then(Value::as_f64) {
        track.patch.gain = (gain as f32).clamp(0.0, 1.0);
    }
    let mut adsr: AdsrParams = track.patch.adsr;
    if let Some(a) = args.get("attack_secs").and_then(Value::as_f64) {
        adsr.attack_secs = a as f32;
    }
    if let Some(d) = args.get("decay_secs").and_then(Value::as_f64) {
        adsr.decay_secs = d as f32;
    }
    if let Some(s) = args.get("sustain_level").and_then(Value::as_f64) {
        adsr.sustain_level = s as f32;
    }
    if let Some(r) = args.get("release_secs").and_then(Value::as_f64) {
        adsr.release_secs = r as f32;
    }
    track.patch.adsr = adsr.sanitized();

    let mut filter: FilterParams = track.filter;
    if let Some(enabled) = args.get("filter_enabled").and_then(Value::as_bool) {
        filter.enabled = enabled;
    }
    if let Some(cutoff) = args.get("filter_cutoff_hz").and_then(Value::as_f64) {
        filter.cutoff_hz = cutoff as f32;
        if !args.contains_key("filter_enabled") {
            filter.enabled = true;
        }
    }
    if let Some(res) = args.get("filter_resonance").and_then(Value::as_f64) {
        filter.resonance = res as f32;
    }
    track.filter = filter.sanitized();
    Ok(())
}

fn action_set_tempo_meter_loop(
    project: &mut Project,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if let Some(bpm) = args.get("bpm").and_then(Value::as_f64) {
        if !bpm.is_finite() {
            return Err("bpm must be finite".to_owned());
        }
        let before = project.tempo_map();
        project.transport.bpm = clamp_bpm(bpm);
        project.retime_audio_for_tempo(&before);
    }
    if let Some(sig_val) = args.get("time_signature") {
        let sig = parse_time_signature(sig_val)?;
        project.transport.time_signature = sig;
    }
    let meter = project.signature_map();
    let mut region = project.transport.loop_region;
    if let Some(enabled) = args.get("loop_enabled").and_then(Value::as_bool) {
        region.enabled = enabled;
    }
    if let Some(bars) = args.get("loop_bars").and_then(Value::as_u64) {
        let bars = u32::try_from(bars.max(1)).unwrap_or(64);
        region = daw_core::LoopRegion::bars(
            0,
            bars,
            project.transport.time_signature,
            args.get("loop_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        );
    } else {
        if let Some(start) = args.get("loop_start") {
            region.start_tick = parse_position(start, &meter)?;
        }
        if let Some(end) = args.get("loop_end") {
            region.end_tick = parse_position(end, &meter)?;
        }
    }
    if !region.is_valid() {
        return Err("loop_end must be strictly after loop_start".to_owned());
    }
    project.transport.loop_region = region;
    Ok(json!({
        "bpm": project.transport.bpm,
        "time_signature": format!(
            "{}/{}",
            project.transport.time_signature.numerator,
            project.transport.time_signature.denominator
        ),
        "loop_region": {
            "enabled": project.transport.loop_region.enabled,
            "start_tick": project.transport.loop_region.start_tick,
            "end_tick": project.transport.loop_region.end_tick,
        }
    }))
}

fn parse_time_signature(val: &Value) -> Result<TimeSignature, String> {
    if let Some(s) = val.as_str()
        && let Some((num_s, den_s)) = s.trim().split_once('/')
    {
        let num: u8 = num_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid numerator in {s:?}"))?;
        let den: u8 = den_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid denominator in {s:?}"))?;
        if (1..=16).contains(&num) && matches!(den, 2 | 4 | 8 | 16) {
            return Ok(TimeSignature {
                numerator: num,
                denominator: den,
            });
        }
        return Err(format!("unsupported time signature {s:?}"));
    }
    Err("time_signature must be a string like \"4/4\", \"3/4\", \"6/8\"".to_owned())
}

fn action_upsert_drum_pattern(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    if !project.track(track_id).is_some_and(Track::accepts_clips) {
        return Err(
            "target track cannot hold clips (it may be a group, return, or frozen)".to_owned(),
        );
    }
    let meter = project.signature_map();
    let start_tick = match args.get("start") {
        Some(v) => parse_position(v, &meter)?,
        None => 0,
    };

    let (clip_id, existed) = if let Some(cid) = args.get("clip_id").and_then(Value::as_u64) {
        (cid, true)
    } else if let Some(existing) = project
        .track(track_id)
        .unwrap()
        .clips
        .iter()
        .find(|c| c.pattern.is_some() && c.start_tick == start_tick)
        .map(|c| c.id)
    {
        (existing, true)
    } else {
        let new_id = project
            .add_pattern(track_id, start_tick)
            .ok_or_else(|| "failed to create step pattern clip".to_owned())?;
        (new_id, false)
    };

    let clip = project
        .clip(track_id, clip_id)
        .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?;
    let start_tick = clip.start_tick;
    let modified = !clip.pattern_in_sync() || !clip.trimmed_takes.is_empty();
    if modified && args.get("replace_modified_midi").and_then(Value::as_bool) != Some(true) {
        return Err(
            "clip contains MIDI outside the step sequencer; pass replace_modified_midi: true to discard it or use write_midi_notes"
                .to_owned(),
        );
    }
    let mut pattern = clip.pattern.as_deref().cloned().unwrap_or_default();

    if let Some(len) = args.get("length").and_then(Value::as_u64) {
        let len_u8 = u8::try_from(len).unwrap_or(0);
        if !matches!(len_u8, 16 | 32 | 64) {
            return Err("pattern `length` must be 16, 32, or 64 steps".to_owned());
        }
        pattern.length = len_u8;
    } else if let Some(bars) = args.get("bars").and_then(Value::as_u64) {
        pattern.length = match bars {
            1 => 16,
            2 => 32,
            4 => 64,
            _ => return Err("`bars` shorthand for a single variation supports 1 (16 steps), 2 (32 steps), or 4 (64 steps); use `chain` for longer sequences".to_owned()),
        };
    }
    if let Some(solo) = args.get("solo_variation").and_then(Value::as_u64) {
        if solo >= 4 {
            return Err("`solo_variation` must be 0..=3 (A..D)".to_owned());
        }
        pattern.solo = solo as u8;
    }
    if let Some(seed) = args.get("seed").and_then(Value::as_u64) {
        pattern.seed = seed as u32;
    }
    if let Some(chain_arr) = args.get("chain").and_then(Value::as_array) {
        let mut chain = Vec::with_capacity(chain_arr.len());
        for entry in chain_arr {
            let v = parse_variation_index(entry)?;
            chain.push(v);
        }
        if chain.len() > MAX_CHAIN {
            return Err(format!("pattern chain length cannot exceed {MAX_CHAIN}"));
        }
        pattern.chain = chain;
    }
    if let Some(swing_val) = args.get("swing") {
        if let Some(global_swing) = swing_val.as_u64() {
            let s = u8::try_from(global_swing).unwrap_or(255).min(75);
            pattern.swing = [s; 16];
        } else if let Some(obj) = swing_val.as_object() {
            for (lane_key, sval) in obj {
                let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
                let s = sval
                    .as_u64()
                    .ok_or_else(|| format!("swing for {lane_key:?} must be integer 0..=75"))?;
                if s > 75 {
                    return Err(format!("swing for {lane_key:?} must be 0..=75"));
                }
                pattern.swing[usize::from(lane)] = s as u8;
            }
        }
    }

    let default_vel = args
        .get("default_velocity")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 127) as u8;
    let clear_existing = args
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(!existed);
    let reset_timing = args
        .get("reset_timing")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(lanes_obj) = args.get("lanes").and_then(Value::as_object) {
        let bank = args
            .get("variation")
            .map(parse_variation_index)
            .transpose()?
            .unwrap_or(pattern.solo);
        apply_lanes_to_variation(
            &mut pattern,
            bank,
            lanes_obj,
            default_vel,
            clear_existing,
            reset_timing,
        )?;
    }
    if let Some(vars_obj) = args.get("variations").and_then(Value::as_object) {
        for (var_key, lanes_val) in vars_obj {
            let bank = parse_variation_index(&Value::String(var_key.clone()))?;
            let lanes_obj = lanes_val.as_object().ok_or_else(|| {
                format!("variation {var_key:?} must be an object mapping drum lane -> grid/hits")
            })?;
            apply_lanes_to_variation(
                &mut pattern,
                bank,
                lanes_obj,
                default_vel,
                clear_existing,
                reset_timing,
            )?;
        }
    }
    if let Some(timing) = args.get("timing") {
        let timing = timing.as_object().ok_or_else(|| {
            "`timing` must map drum lane -> { step: ticks }, e.g. {\"snare\": {\"4\": 30}}"
                .to_owned()
        })?;
        let bank = args
            .get("variation")
            .map(parse_variation_index)
            .transpose()?
            .unwrap_or(pattern.solo);
        apply_timing_to_variation(&mut pattern, bank, timing)?;
    }
    if !pattern.valid() {
        return Err("constructed drum pattern violated pattern validation rules".to_owned());
    }

    if let Some(clip_name) = args.get("clip_name").and_then(Value::as_str)
        && !clip_name.trim().is_empty()
    {
        project.clip_mut(track_id, clip_id).unwrap().name = clip_name.trim().to_owned();
    }

    if modified {
        // Seed an empty, synchronized pattern so core can safely render the new one.
        project.clear_clip(track_id, clip_id);
        let clip = project.clip_mut(track_id, clip_id).unwrap();
        clip.offset_ticks = 0;
        let seeded = Pattern::default();
        if clip.looped {
            clip.loop_length_ticks = Some(seeded.duration());
        } else {
            clip.length_ticks = seeded.duration();
            clip.loop_length_ticks = None;
        }
        clip.pattern = Some(Box::new(seeded));
    }

    let duration = pattern.duration();
    let changed = project.clip(track_id, clip_id).unwrap().pattern.as_deref() != Some(&pattern);
    if changed && !project.update_pattern(track_id, clip_id, pattern) {
        return Err("could not update drum pattern".to_owned());
    }

    if let Some(looped) = args.get("looped").and_then(Value::as_bool) {
        project.set_clip_looped(track_id, clip_id, looped);
    }
    if let Some(loop_len) = args.get("clip_length") {
        let len_ticks = parse_duration(loop_len, &meter, start_tick)?;
        project.resize_clip(track_id, clip_id, len_ticks);
    } else if (changed || modified)
        && let Some(clip) = project.clip(track_id, clip_id)
        && clip.looped
        && clip.length_ticks < duration
    {
        project.resize_clip(track_id, clip_id, duration);
    }

    *focus = Some((track_id, Some(clip_id)));
    let clip = project.clip(track_id, clip_id).unwrap();
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "clip_name": clip.name,
        "duration_ticks": duration,
        "note_count": clip.notes.len(),
        "looped": clip.looped,
        "length_ticks": clip.length_ticks,
    }))
}

fn parse_variation_index(val: &Value) -> Result<u8, String> {
    if let Some(n) = val.as_u64() {
        if n < 4 {
            return Ok(n as u8);
        }
        return Err(format!("variation index {n} must be 0..=3"));
    }
    if let Some(s) = val.as_str() {
        return match s.trim().to_ascii_uppercase().as_str() {
            "A" | "0" => Ok(0),
            "B" | "1" => Ok(1),
            "C" | "2" => Ok(2),
            "D" | "3" => Ok(3),
            other => Err(format!("unknown variation {other:?}; use A/B/C/D or 0..3")),
        };
    }
    Err("variation must be 0..3 or \"A\"..\"D\"".to_owned())
}

/// Rewriting a lane keeps the timing the user gave each step that still has
/// a hit, unless `reset_timing` is set or the step object names its own nudge.
fn apply_lanes_to_variation(
    pattern: &mut Pattern,
    bank: u8,
    lanes_obj: &Map<String, Value>,
    default_vel: u8,
    clear_existing: bool,
    reset_timing: bool,
) -> Result<(), String> {
    let prior = pattern.clone();
    let kept_nudge = |lane: u8, step: u8| {
        if reset_timing {
            0
        } else {
            prior.hit(bank, lane, step).map_or(0, |hit| hit.nudge)
        }
    };
    if clear_existing {
        for lane in 0..16_u8 {
            for step in 0..64_u8 {
                pattern.set(bank, lane, step, None);
            }
        }
    }
    for (lane_key, val) in lanes_obj {
        let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
        if !clear_existing {
            for step in 0..64_u8 {
                pattern.set(bank, lane, step, None);
            }
        }
        if let Some(grid) = val.as_str() {
            for (step, hit) in parse_step_grid(grid, pattern.length, default_vel)? {
                let nudge = kept_nudge(lane, step);
                pattern.set(bank, lane, step, Some(Hit { nudge, ..hit }));
            }
        } else if let Some(steps) = val.as_array() {
            for item in steps {
                if let Some(step_idx) = item.as_u64() {
                    let s = u8::try_from(step_idx)
                        .ok()
                        .filter(|&x| x < pattern.length)
                        .ok_or_else(|| {
                            format!("step {step_idx} out of range 0..{}", pattern.length)
                        })?;
                    pattern.set(
                        bank,
                        lane,
                        s,
                        Some(Hit {
                            velocity: default_vel,
                            nudge: kept_nudge(lane, s),
                            ..Hit::default()
                        }),
                    );
                } else if let Some(obj) = item.as_object() {
                    let s_num = obj
                        .get("step")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "step object requires integer `step`".to_owned())?;
                    let s = u8::try_from(s_num)
                        .ok()
                        .filter(|&x| x < pattern.length)
                        .ok_or_else(|| {
                            format!("step {s_num} out of range 0..{}", pattern.length)
                        })?;
                    let velocity = obj
                        .get("velocity")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::from(default_vel))
                        .clamp(1, 127) as u8;
                    let chance = obj
                        .get("chance")
                        .and_then(Value::as_u64)
                        .unwrap_or(100)
                        .min(100) as u8;
                    let repeats = obj
                        .get("repeats")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .clamp(1, 4) as u8;
                    let accent = obj.get("accent").and_then(Value::as_bool).unwrap_or(false);
                    let nudge = match obj.get("nudge") {
                        Some(value) => parse_nudge(value, s)?,
                        None => kept_nudge(lane, s),
                    };
                    pattern.set(
                        bank,
                        lane,
                        s,
                        Some(Hit {
                            velocity,
                            chance,
                            repeats,
                            accent,
                            nudge,
                        }),
                    );
                } else {
                    return Err(format!("invalid step entry in lane {lane_key:?}"));
                }
            }
        } else {
            return Err(format!(
                "lane {lane_key:?} must be a step string (\"x...x...\") or array of steps"
            ));
        }
    }
    Ok(())
}

/// Reads a per-hit timing offset in ticks and checks it against the step:
/// half a step either way, and never before the pattern starts.
fn parse_nudge(value: &Value, step: u8) -> Result<i16, String> {
    let range = Pattern::nudge_range(step);
    value
        .as_i64()
        .and_then(|ticks| i16::try_from(ticks).ok())
        .filter(|ticks| range.contains(ticks))
        .ok_or_else(|| {
            format!(
                "nudge for step {step} must be an integer from {} to {} ticks (negative plays early)",
                range.start(),
                range.end()
            )
        })
}

/// Moves existing hits off the grid without restating them: `timing` maps a
/// lane to `{ "step": ticks }`. A step without a hit is an error.
fn apply_timing_to_variation(
    pattern: &mut Pattern,
    bank: u8,
    timing: &Map<String, Value>,
) -> Result<(), String> {
    for (lane_key, steps) in timing {
        let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
        let steps = steps.as_object().ok_or_else(|| {
            format!("timing for {lane_key:?} must map step numbers to ticks, e.g. {{\"4\": 30}}")
        })?;
        for (step_key, ticks) in steps {
            let step = step_key
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|&step| step < pattern.length)
                .ok_or_else(|| {
                    format!(
                        "timing step {step_key:?} out of range 0..{}",
                        pattern.length
                    )
                })?;
            let nudge = parse_nudge(ticks, step)?;
            let hit = pattern.hit(bank, lane, step).ok_or_else(|| {
                format!("timing for {lane_key:?} step {step}: no hit on that step to move")
            })?;
            pattern.set(bank, lane, step, Some(Hit { nudge, ..hit }));
        }
    }
    Ok(())
}

/// Clip-local bar and beat numbering starts at the clip onset. Keep later
/// signature changes at their original timeline positions.
fn clip_signature_map(project: &Project, start_tick: u64) -> daw_core::SignatureMap {
    let timeline = project.signature_map();
    if start_tick == 0 {
        return timeline;
    }
    let changes: Vec<_> = project
        .signature_points
        .iter()
        .filter(|p| p.tick > start_tick)
        .map(|p| daw_core::SignaturePoint {
            tick: p.tick - start_tick,
            ..*p
        })
        .collect();
    daw_core::SignatureMap::new(timeline.at(start_tick), &changes)
}

fn action_write_midi_notes(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    if !project.track(track_id).is_some_and(Track::accepts_clips) {
        return Err("target track cannot hold MIDI clips".to_owned());
    }
    let meter = project.signature_map();
    let clip_start = match args.get("clip_start") {
        Some(v) => parse_position(v, &meter)?,
        None => 0,
    };
    let clip_name = args
        .get("clip_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let clip_id = if let Some(cid) = args.get("clip_id") {
        cid.as_u64()
            .ok_or_else(|| "clip_id must be a non-negative integer".to_owned())?
    } else if let Some(name) = clip_name
        && let Some(found) = project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
    {
        found
    } else if !args.contains_key("clip_start")
        && clip_name.is_none()
        && let Some(first) = project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|c| c.pattern.is_none())
            .map(|c| c.id)
    {
        first
    } else {
        let len_ticks = match args.get("clip_length") {
            Some(v) => parse_duration(v, &meter, clip_start)?,
            None => clip_signature_map(project, clip_start).bar_tick(4),
        };
        project
            .add_clip(
                track_id,
                clip_name.unwrap_or("MIDI Clip"),
                clip_start,
                len_ticks,
            )
            .ok_or_else(|| "failed to create MIDI clip".to_owned())?
    };

    // clear_clip also returns false for an existing empty clip, a valid no-op.
    let clip_start = project
        .clip(track_id, clip_id)
        .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?
        .start_tick;
    if let Some(len_val) = args.get("clip_length") {
        let len_ticks = parse_duration(len_val, &meter, clip_start)?;
        project.resize_clip(track_id, clip_id, len_ticks);
    }
    if let Some(looped) = args.get("looped").and_then(Value::as_bool) {
        project.set_clip_looped(track_id, clip_id, looped);
    }

    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("append")
        .trim()
        .to_ascii_lowercase();
    match mode.as_str() {
        "append" => {}
        "replace" | "clear" => {
            project.clear_clip(track_id, clip_id);
        }
        other => {
            return Err(format!(
                "unknown mode {other:?}; use append, replace, or clear"
            ));
        }
    }
    if mode == "clear" {
        *focus = Some((track_id, Some(clip_id)));
        return Ok(json!({ "track_id": track_id, "clip_id": clip_id, "note_count": 0 }));
    }

    let notes_arr = args.get("notes").and_then(Value::as_array).ok_or_else(|| {
        "write_midi_notes requires a `notes` array (unless mode is \"clear\")".to_owned()
    })?;
    let local_meter = clip_signature_map(project, clip_start);
    let clip_editable_len = {
        let clip = project
            .clip(track_id, clip_id)
            .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?;
        if clip.looped {
            clip.loop_cycle_ticks().min(clip.length_ticks.max(1))
        } else {
            clip.length_ticks
        }
    };
    let is_looped = project.clip(track_id, clip_id).is_some_and(|c| c.looped);
    let auto_extend = args
        .get("auto_extend")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut added_ids = Vec::new();
    let mut max_end = clip_editable_len;
    for (idx, item) in notes_arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("note #{idx} must be an object"))?;
        let start_tick = match obj.get("start") {
            Some(v) => parse_position(v, &local_meter)?,
            None => 0,
        };
        let duration_ticks = match obj.get("duration") {
            Some(v) => parse_duration(v, &local_meter, start_tick)?,
            None => u64::from(daw_core::PPQ) / 2, // default 1/8 note
        };
        let velocity = obj
            .get("velocity")
            .and_then(Value::as_u64)
            .unwrap_or(96)
            .clamp(1, 127) as u8;
        let pitches: Vec<u8> = if let Some(arr) = obj.get("pitches").and_then(Value::as_array) {
            arr.iter().map(parse_pitch).collect::<Result<Vec<_>, _>>()?
        } else if let Some(p) = obj.get("pitch") {
            vec![parse_pitch(p)?]
        } else {
            return Err(format!("note #{idx} requires `pitch` or `pitches`"));
        };
        if is_looped && start_tick >= clip_editable_len {
            return Err(format!(
                "note #{idx} start_tick ({start_tick}) exceeds looped clip length ({clip_editable_len} ticks); pass clip_length or disable clip looping first"
            ));
        }
        let note_end = start_tick.saturating_add(duration_ticks);
        max_end = max_end.max(note_end);

        for pitch in pitches {
            if let Some(nid) = project.add_note(
                track_id,
                clip_id,
                pitch,
                velocity,
                start_tick,
                duration_ticks,
            ) {
                added_ids.push(nid);
            }
        }
    }

    if auto_extend && !is_looped && max_end > clip_editable_len {
        let new_len = meter
            .next(
                clip_start.saturating_add(max_end.saturating_sub(1)),
                daw_core::GridDivision::Bar,
            )
            .saturating_sub(clip_start)
            .max(max_end);
        project.resize_clip(track_id, clip_id, new_len);
    }

    if let Some(clip) = project.clip_mut(track_id, clip_id) {
        clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
    }
    *focus = Some((track_id, Some(clip_id)));
    let clip = project.clip(track_id, clip_id).unwrap();
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "added_count": added_ids.len(),
        "total_notes": clip.notes.len(),
        "length_ticks": clip.length_ticks,
    }))
}

fn action_transform_notes(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let track = project
        .track(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    let clip_id = resolve_clip_id(track, args)?;
    let note_ids: Vec<u64> = args
        .get("note_ids")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    let op = args
        .get("operation")
        .and_then(Value::as_str)
        .ok_or_else(|| "transform_notes requires `operation`".to_owned())?
        .trim()
        .to_ascii_lowercase();

    let affected = match op.as_str() {
        "humanize" => {
            let timing = args
                .get("timing_ticks")
                .and_then(Value::as_u64)
                .unwrap_or(16);
            let vel = args
                .get("velocity_range")
                .and_then(Value::as_u64)
                .unwrap_or(10) as u8;
            let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(1);
            project.humanize_notes(track_id, clip_id, &note_ids, timing, vel, seed)
        }
        "chop" => {
            let clip = project.clip(track_id, clip_id).unwrap();
            let meter = clip_signature_map(project, clip.start_tick);
            let step_at = |tick| match args.get("step") {
                Some(v) => parse_duration(v, &meter, tick),
                None => Ok(u64::from(daw_core::PPQ) / 4),
            };
            if project.signature_points.is_empty() || !args.contains_key("step") {
                project.chop_notes(track_id, clip_id, &note_ids, step_at(0)?)
            } else {
                // One core chop accepts a single tick length. Group original notes
                // by that length so a new slice can never be chopped a second time.
                let selected: std::collections::HashSet<_> = note_ids.iter().copied().collect();
                let mut groups = BTreeMap::<u64, Vec<u64>>::new();
                for note in &clip.notes {
                    if selected.is_empty() || selected.contains(&note.id) {
                        let step = step_at(note.start_tick)?;
                        if note.duration_ticks > step {
                            groups.entry(step).or_default().push(note.id);
                        }
                    }
                }
                let mut chopped = 0;
                for (step, ids) in groups {
                    if project.chop_notes(track_id, clip_id, &ids, step) != ids.len() {
                        return Err("could not chop all selected notes".to_owned());
                    }
                    chopped += ids.len();
                }
                chopped
            }
        }
        "strum" => {
            let spread = args
                .get("spread_ticks")
                .and_then(Value::as_i64)
                .unwrap_or(20);
            project.strum_notes(track_id, clip_id, &note_ids, spread)
        }
        "transpose" => {
            let semitones = args
                .get("semitones")
                .and_then(Value::as_i64)
                .ok_or_else(|| "transpose requires integer `semitones`".to_owned())?
                .clamp(-127, 127) as i8;
            if note_ids.is_empty() {
                if project.transpose_clip(track_id, clip_id, semitones) {
                    project.clip(track_id, clip_id).map_or(0, |c| c.notes.len())
                } else {
                    0
                }
            } else if project.transpose_notes(track_id, clip_id, &note_ids, semitones) {
                note_ids.len()
            } else {
                0
            }
        }
        "scale_time" => {
            let num = args.get("num").and_then(Value::as_u64).unwrap_or(1);
            let den = args.get("den").and_then(Value::as_u64).unwrap_or(2);
            project.try_scale_notes_time(track_id, clip_id, &note_ids, num, den)?
        }
        "legato" => project.legato_notes(track_id, clip_id, &note_ids),
        "reverse" => project.reverse_notes(track_id, clip_id, &note_ids),
        "invert" => project.invert_notes(track_id, clip_id, &note_ids),
        other => {
            return Err(format!(
                "unknown transform operation {other:?}; use humanize, chop, strum, transpose, scale_time, legato, reverse, or invert"
            ));
        }
    };
    *focus = Some((track_id, Some(clip_id)));
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "operation": op,
        "affected_notes": affected,
    }))
}

fn action_edit_midi_notes(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let track = project
        .track(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    let clip_id = resolve_clip_id(track, args)?;
    let clip = project
        .clip(track_id, clip_id)
        .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?;
    let meter = clip_signature_map(project, clip.start_tick);

    let note_ids: Vec<u64> = args
        .get("note_ids")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    let filter_pitch = args.get("pitch_filter").map(parse_pitch).transpose()?;
    let start_from = args
        .get("start_from")
        .map(|v| parse_position(v, &meter))
        .transpose()?;
    let start_to = args
        .get("start_to")
        .map(|v| parse_position(v, &meter))
        .transpose()?;
    let select_all = args.get("all").and_then(Value::as_bool).unwrap_or(false);

    if !select_all
        && note_ids.is_empty()
        && filter_pitch.is_none()
        && start_from.is_none()
        && start_to.is_none()
    {
        return Err(
            "edit_midi_notes requires `note_ids`, `start_from`/`start_to`, `pitch_filter`, or `all: true`"
                .to_owned(),
        );
    }

    let (matched_ids, is_looped, loop_len) = {
        let ids: Vec<u64> = clip
            .notes
            .iter()
            .filter(|n| note_ids.is_empty() || note_ids.contains(&n.id))
            .filter(|n| filter_pitch.is_none_or(|p| n.pitch == p))
            .filter(|n| match (start_from, start_to) {
                (Some(from), Some(to)) if from == to => n.start_tick == from,
                (Some(from), Some(to)) => n.start_tick >= from && n.start_tick < to,
                (Some(from), None) => n.start_tick >= from,
                (None, Some(to)) => n.start_tick < to,
                (None, None) => true,
            })
            .map(|n| n.id)
            .collect();
        (
            ids,
            clip.looped,
            clip.loop_cycle_ticks().min(clip.length_ticks.max(1)),
        )
    };

    if args.get("delete").and_then(Value::as_bool).unwrap_or(false) {
        let deleted = project.delete_notes(track_id, clip_id, &matched_ids);
        *focus = Some((track_id, Some(clip_id)));
        let total = project.clip(track_id, clip_id).map_or(0, |c| c.notes.len());
        return Ok(json!({
            "track_id": track_id,
            "clip_id": clip_id,
            "deleted_count": deleted,
            "total_notes": total,
        }));
    }

    let new_pitch = args.get("pitch").map(parse_pitch).transpose()?;
    let new_velocity = args
        .get("velocity")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(1, 127) as u8);
    let new_start = args
        .get("start")
        .or_else(|| args.get("start_tick"))
        .map(|v| parse_position(v, &meter))
        .transpose()?;
    let start_delta_ticks = args.get("start_delta_ticks").and_then(Value::as_i64);
    let new_duration = args.get("duration").or_else(|| args.get("duration_ticks"));

    if new_pitch.is_none()
        && new_velocity.is_none()
        && new_start.is_none()
        && start_delta_ticks.is_none()
        && new_duration.is_none()
    {
        return Err(
            "edit_midi_notes requires `delete: true` or at least one update field (`pitch`, `velocity`, `start`, `start_delta_ticks`, `duration`)"
                .to_owned(),
        );
    }

    let mut updated = 0_usize;
    for nid in &matched_ids {
        let current = project
            .clip(track_id, clip_id)
            .and_then(|c| c.notes.iter().find(|n| n.id == *nid))
            .map(|n| (n.start_tick, n.pitch));
        let Some((cur_start, cur_pitch)) = current else {
            continue;
        };
        let target_pitch = new_pitch.unwrap_or(cur_pitch);
        let base_start = new_start.unwrap_or(cur_start);
        let target_start = match start_delta_ticks {
            Some(delta) if delta >= 0 => base_start.saturating_add(delta as u64),
            Some(delta) => base_start.saturating_sub(delta.unsigned_abs()),
            None => base_start,
        };
        if is_looped && target_start >= loop_len {
            return Err(format!(
                "updated note start ({target_start}) exceeds looped clip length ({loop_len} ticks)"
            ));
        }
        let mut changed = false;
        changed |= project.move_note(track_id, clip_id, *nid, target_start, target_pitch);
        if let Some(vel) = new_velocity {
            changed |= project.set_note_velocity(track_id, clip_id, *nid, vel);
        }
        if let Some(value) = new_duration {
            let dur = parse_duration(value, &meter, target_start)?;
            changed |= project.resize_note(track_id, clip_id, *nid, dur);
        }
        if changed {
            updated += 1;
        }
    }
    if let Some(clip) = project.clip_mut(track_id, clip_id) {
        clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
    }
    *focus = Some((track_id, Some(clip_id)));
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "matched_count": matched_ids.len(),
        "updated_count": updated,
    }))
}

fn action_quantize_notes(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let track = project
        .track(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    let clip_id = resolve_clip_id(track, args)?;
    // Core's Beat and Bar are meter-relative. A written note fraction always
    // uses the same number of PPQ ticks, including in compound and cut time.
    enum Grid {
        Musical(GridDivision),
        Fixed(u64, &'static str),
    }
    let grid = match args
        .get("grid")
        .and_then(Value::as_str)
        .unwrap_or("1/16")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "bar" => Grid::Musical(GridDivision::Bar),
        "beat" => Grid::Musical(GridDivision::Beat),
        "1/1" => Grid::Fixed(4 * u64::from(daw_core::PPQ), "1/1"),
        "1/4" => Grid::Fixed(u64::from(daw_core::PPQ), "1/4"),
        "1/8" | "eighth" => Grid::Musical(GridDivision::Eighth),
        "1/8t" | "eighth_triplet" => Grid::Musical(GridDivision::EighthTriplet),
        "1/16" | "sixteenth" => Grid::Musical(GridDivision::Sixteenth),
        "1/16t" | "sixteenth_triplet" => Grid::Musical(GridDivision::SixteenthTriplet),
        "1/32" | "thirtysecond" => Grid::Musical(GridDivision::ThirtySecond),
        other => {
            return Err(format!(
                "unsupported quantize grid {other:?}; use \"1/1\", \"1/4\", \"1/8\", \"1/8t\", \"1/16\", \"1/16t\", \"1/32\", \"beat\", or \"bar\""
            ));
        }
    };
    let strength = args
        .get("strength")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let swing = args
        .get("swing")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0) as f32;
    let note_ids: Vec<u64> = args
        .get("note_ids")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();

    let meter = project.signature_map();
    let (clip_start, is_looped, loop_len, notes_snapshot) = {
        let clip = project
            .clip(track_id, clip_id)
            .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?;
        let snap: Vec<(u64, u64, u8)> = clip
            .notes
            .iter()
            .filter(|n| note_ids.is_empty() || note_ids.contains(&n.id))
            .map(|n| (n.id, n.start_tick, n.pitch))
            .collect();
        (
            clip.start_tick,
            clip.looped,
            clip.loop_cycle_ticks().min(clip.length_ticks.max(1)),
            snap,
        )
    };

    let mut moved = 0_usize;
    for (nid, old_start, pitch) in &notes_snapshot {
        let abs_tick = clip_start.saturating_add(*old_start);
        let (step, snapped_abs) = match grid {
            Grid::Fixed(step, _) => (step, snap_tick_with_swing(abs_tick, step, swing)),
            Grid::Musical(division) => {
                let step = division.ticks(meter.at(abs_tick));
                let snapped = if !division.is_triplet() && swing > 0.0 {
                    snap_tick_with_swing(abs_tick, step, swing)
                } else {
                    meter.snap(abs_tick, division)
                };
                (step, snapped)
            }
        };
        let mut target_local = snapped_abs.saturating_sub(clip_start);
        if is_looped && target_local >= loop_len {
            target_local = loop_len.saturating_sub(step);
        }
        let blended = ((*old_start as f64) + ((target_local as f64 - *old_start as f64) * strength))
            .round()
            .max(0.0) as u64;
        if project.move_note(track_id, clip_id, *nid, blended, *pitch) {
            moved += 1;
        }
    }
    if let Some(clip) = project.clip_mut(track_id, clip_id) {
        clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
    }
    *focus = Some((track_id, Some(clip_id)));
    let label = match grid {
        Grid::Fixed(_, label) => label,
        Grid::Musical(division) => division.label(),
    };
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "grid": label,
        "strength": strength,
        "swing": swing,
        "considered": notes_snapshot.len(),
        "moved": moved,
    }))
}

fn action_load_drum_rack_pad(
    project: &mut Project,
    args: &Map<String, Value>,
    decoded_samples: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = resolve_track_id(project, args, "track")?;
    let pad_val = args.get("pad").ok_or_else(|| {
        "load_drum_rack_pad requires `pad` (0..15, pitch 36..51, or drum alias)".to_owned()
    })?;
    let pad = resolve_drum_rack_pad(pad_val)?;

    let cfg = project
        .track_mut(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?
        .clap_instrument
        .as_mut()
        .filter(|c| c.plugin_id == DRUM_RACK_ID)
        .ok_or_else(|| {
            format!(
                "track {track_id} does not have Drum Rack mounted; mount plugin \"drum-rack\" first"
            )
        })?;

    if args.get("clear").and_then(Value::as_bool).unwrap_or(false) {
        cfg.state_blob = clear_pad(&cfg.state_blob, pad).into();
        *focus = Some((track_id, None));
        return Ok(json!({
            "track_id": track_id,
            "pad": pad,
            "midi_note": RACK_BASE_KEY + pad as u8,
            "cleared": true,
        }));
    }

    let mut meta: DrumPadMeta = pad_metas(&cfg.state_blob)[pad].clone();
    let sample_path = args
        .get("sample_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(path_str) = sample_path {
        let decoded = decoded_samples
            .get(path_str)
            .ok_or_else(|| format!("sample {path_str:?} was not pre-decoded by host"))?;
        let frames = decoded.left_slice().len().min(decoded.right_slice().len());
        if frames == 0 {
            return Err(format!("sample {path_str:?} contains 0 frames"));
        }
        if frames > MAX_PAD_FRAMES {
            return Err(format!(
                "sample {path_str:?} is too long for a drum pad ({frames} frames, max {MAX_PAD_FRAMES})"
            ));
        }
        let other_frames: usize = pad_sample_frames(&cfg.state_blob)
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != pad)
            .map(|(_, f)| *f)
            .fold(0_usize, usize::saturating_add);
        if other_frames.saturating_add(frames) > MAX_RACK_TOTAL_FRAMES {
            return Err(format!(
                "drum rack sample memory budget exceeded ({} > {MAX_RACK_TOTAL_FRAMES} frames)",
                other_frames.saturating_add(frames)
            ));
        }
        if !args.contains_key("name")
            && let Some(stem) = Path::new(path_str).file_stem().and_then(|s| s.to_str())
        {
            meta.name = stem.to_owned();
        }
        meta.sample_rate = decoded.sample_rate;
        meta.frame_count = frames as u32;
        apply_pad_meta_overrides(&mut meta, args);
        cfg.state_blob =
            set_pad_sample_ref(&cfg.state_blob, pad, &meta, SampleRef::whole(path_str)).into();
    } else {
        apply_pad_meta_overrides(&mut meta, args);
        cfg.state_blob = update_pad_meta(&cfg.state_blob, pad, &meta).into();
    }

    let ref_path = pad_sample_ref(&cfg.state_blob, pad).map(|r| r.path);
    *focus = Some((track_id, None));
    Ok(json!({
        "track_id": track_id,
        "pad": pad,
        "midi_note": RACK_BASE_KEY + pad as u8,
        "name": meta.name,
        "sample_path": ref_path,
        "sample_rate": meta.sample_rate,
        "frames": meta.frame_count,
        "gain_db": meta.gain_db,
        "pan": meta.pan,
        "pitch_semitones": meta.pitch_semitones,
        "one_shot": meta.one_shot,
        "reverse": meta.reverse,
        "choke_group": meta.choke_group,
    }))
}

fn apply_pad_meta_overrides(meta: &mut DrumPadMeta, args: &Map<String, Value>) {
    if let Some(name) = args.get("name").and_then(Value::as_str) {
        meta.name = name.trim().to_owned();
    }
    if let Some(g) = args.get("gain_db").and_then(Value::as_f64) {
        meta.gain_db = (g as f32).clamp(-60.0, 24.0);
    }
    if let Some(p) = args.get("pan").and_then(Value::as_f64) {
        meta.pan = (p as f32).clamp(-1.0, 1.0);
    }
    if let Some(semi) = args.get("pitch_semitones").and_then(Value::as_f64) {
        meta.pitch_semitones = (semi as f32).clamp(-24.0, 24.0);
    }
    if let Some(s) = args.get("start_frac").and_then(Value::as_f64) {
        meta.start_frac = (s as f32).clamp(0.0, 0.99);
    }
    if let Some(e) = args.get("end_frac").and_then(Value::as_f64) {
        meta.end_frac = (e as f32).clamp(0.01, 1.0);
    }
    if let Some(d) = args.get("decay_secs").and_then(Value::as_f64) {
        meta.decay_secs = (d as f32).clamp(0.01, 30.0);
    }
    if let Some(b) = args.get("one_shot").and_then(Value::as_bool) {
        meta.one_shot = b;
    }
    if let Some(b) = args.get("reverse").and_then(Value::as_bool) {
        meta.reverse = b;
    }
    if let Some(b) = args.get("muted").and_then(Value::as_bool) {
        meta.muted = b;
    }
    if let Some(b) = args.get("solo").and_then(Value::as_bool) {
        meta.solo = b;
    }
    if let Some(c) = args.get("choke_group").and_then(Value::as_u64) {
        meta.choke_group = c.min(16) as u8;
    }
}

/// Searches `cached_files` or configured sample folders for matching audio files.
pub fn search_sample_library(
    configured_folders: &[PathBuf],
    cached_files: &[PathBuf],
    favorites: &[PathBuf],
    args: &Map<String, Value>,
) -> Result<Value, String> {
    const AUDIO_EXTS: &[&str] = &["wav", "flac", "mp3", "ogg"];
    const MAX_WALK_FILES: usize = 10_000;
    const MAX_WALK_DEPTH: usize = 6;

    fn is_audio_path(p: &Path) -> bool {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| AUDIO_EXTS.iter().any(|&ok| ext.eq_ignore_ascii_case(ok)))
    }

    fn walk_dir(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<PathBuf>, max: usize) {
        if depth > max_depth || out.len() >= max {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= max {
                break;
            }
            let path = entry.path();
            if path.is_dir() {
                walk_dir(&path, depth + 1, max_depth, out, max);
            } else if path.is_file() && is_audio_path(&path) {
                out.push(path);
            }
        }
    }

    let custom_folder = args
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(ref dir) = custom_folder
        && !dir.is_dir()
    {
        return Err(format!("sample folder {:?} does not exist", dir.display()));
    }

    let favorites_only = args
        .get("favorites_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut pool: Vec<PathBuf> = if let Some(ref dir) = custom_folder {
        let mut walked = Vec::new();
        walk_dir(dir, 0, MAX_WALK_DEPTH, &mut walked, MAX_WALK_FILES);
        walked
    } else if favorites_only {
        favorites.to_vec()
    } else if !cached_files.is_empty() {
        cached_files.to_vec()
    } else {
        let mut walked = Vec::new();
        for dir in configured_folders {
            walk_dir(dir, 0, MAX_WALK_DEPTH, &mut walked, MAX_WALK_FILES);
        }
        walked
    };
    pool.sort();
    pool.dedup();

    let tokens: Vec<String> = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(40)
        .clamp(1, 200) as usize;

    let mut matched: Vec<(bool, String, PathBuf)> = pool
        .into_iter()
        .filter(|p| !favorites_only || favorites.contains(p))
        .filter(|p| {
            if tokens.is_empty() {
                return true;
            }
            let hay = p.to_string_lossy().to_ascii_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .map(|p| {
            let fav = favorites.contains(&p);
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            (fav, name, p)
        })
        .collect();
    matched.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let total_matched = matched.len();
    let samples: Vec<Value> = matched
        .into_iter()
        .take(limit)
        .map(|(fav, _, p)| {
            json!({
                "path": p.display().to_string(),
                "name": p.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                "folder": p.parent().map(|d| d.display().to_string()).unwrap_or_default(),
                "favorite": fav,
            })
        })
        .collect();

    Ok(json!({
        "count": samples.len(),
        "total_matched": total_matched,
        "configured_folders": configured_folders.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
        "samples": samples,
    }))
}

fn resolve_track_id(
    project: &Project,
    args: &Map<String, Value>,
    key: &str,
) -> Result<u64, String> {
    if let Some(v) = args.get(key) {
        return resolve_track_id_value(project, v);
    }
    if let Some(v) = args.get(&format!("{key}_id")) {
        return resolve_track_id_value(project, v);
    }
    Err(format!("missing `{key}` (track ID or track name)"))
}

fn resolve_track_id_value(project: &Project, value: &Value) -> Result<u64, String> {
    if let Some(id) = value.as_u64() {
        if project.track(id).is_some() {
            return Ok(id);
        }
        return Err(format!("track ID {id} not found"));
    }
    if let Some(s) = value.as_str() {
        return resolve_track_id_str(project, s);
    }
    Err("track identifier must be a numeric track ID or track name".to_owned())
}

fn resolve_track_id_str(project: &Project, raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if let Ok(id) = trimmed.parse::<u64>()
        && project.track(id).is_some()
    {
        return Ok(id);
    }
    let exact: Vec<u64> = project
        .tracks
        .iter()
        .filter(|t| t.name.eq_ignore_ascii_case(trimmed))
        .map(|t| t.id)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!(
            "multiple tracks are named {trimmed:?}; pass numeric track_id ({exact:?})"
        ));
    }
    Err(format!("track {trimmed:?} not found"))
}

fn resolve_clip_id(track: &Track, args: &Map<String, Value>) -> Result<u64, String> {
    if let Some(v) = args.get("clip_id").or_else(|| args.get("clip")) {
        if let Some(id) = v.as_u64() {
            if track.clips.iter().any(|c| c.id == id) {
                return Ok(id);
            }
            return Err(format!(
                "MIDI clip {id} not found on track {:?}",
                track.name
            ));
        }
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if let Ok(id) = trimmed.parse::<u64>()
                && track.clips.iter().any(|c| c.id == id)
            {
                return Ok(id);
            }
            if let Some(c) = track
                .clips
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(trimmed))
            {
                return Ok(c.id);
            }
            return Err(format!(
                "MIDI clip {trimmed:?} not found on track {:?}",
                track.name
            ));
        }
    }
    track
        .clips
        .first()
        .map(|c| c.id)
        .ok_or_else(|| format!("track {:?} has no MIDI clips", track.name))
}

fn resolve_target_slot(
    project: &Project,
    args: &Map<String, Value>,
) -> Result<(u64, ClapPluginRole), String> {
    let is_master = args
        .get("track")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("master"))
        || args.get("track_id").and_then(Value::as_u64) == Some(MASTER_BUS_ID);
    let track_id = if is_master {
        MASTER_BUS_ID
    } else {
        resolve_track_id(project, args, "track")?
    };

    let slot_str = args
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(if is_master { "effect" } else { "instrument" })
        .trim()
        .to_ascii_lowercase();
    let role = if matches!(slot_str.as_str(), "instrument" | "inst") && !is_master {
        ClapPluginRole::Instrument
    } else if let Some(idx_str) = slot_str.strip_prefix("effect:") {
        let idx: u8 = idx_str
            .trim()
            .parse()
            .map_err(|_| format!("invalid effect slot {slot_str:?}"))?;
        ClapPluginRole::Effect(idx)
    } else if matches!(slot_str.as_str(), "effect" | "fx") {
        let idx = args
            .get("effect_index")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u8;
        ClapPluginRole::Effect(idx)
    } else {
        return Err(format!(
            "invalid plug-in slot {slot_str:?}; use \"instrument\" or \"effect\" (with optional `effect_index`)"
        ));
    };
    Ok((track_id, role))
}

fn project_slot_mut(
    project: &mut Project,
    track_id: u64,
    role: ClapPluginRole,
) -> Option<&mut ClapPluginConfig> {
    if track_id == MASTER_BUS_ID {
        return match role {
            ClapPluginRole::Effect(idx) => project.master_effects.get_mut(usize::from(idx)),
            ClapPluginRole::Instrument => None,
        };
    }
    let track = project.track_mut(track_id)?;
    match role {
        ClapPluginRole::Instrument => track.clap_instrument.as_mut(),
        ClapPluginRole::Effect(idx) => track.clap_effects.get_mut(usize::from(idx)),
    }
}

fn role_label(role: ClapPluginRole) -> String {
    match role {
        ClapPluginRole::Instrument => "instrument".to_owned(),
        ClapPluginRole::Effect(i) => format!("effect:{i}"),
    }
}

/// Returns the step-sequencer GM pitch map for documentation/introspection.
#[must_use]
pub fn drum_lane_legend() -> BTreeMap<String, u8> {
    PITCHES
        .iter()
        .enumerate()
        .map(|(i, &p)| (drum_lane_name(i).to_owned(), p))
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use daw_core::UndoHistory;

    pub(crate) struct TestHost {
        pub project: Project,
        pub history: UndoHistory,
        pub discovered: Vec<DiscoveredClapPlugin>,
        pub playing: bool,
        pub playhead_tick: u64,
        pub metronome_enabled: bool,
        pub metronome_gain: f32,
        pub last_sync: SyncHints,
        pub scan: PluginScanStatus,
        pub scans_started: usize,
    }

    impl Default for TestHost {
        fn default() -> Self {
            Self {
                project: Project::demo_4bar(),
                history: UndoHistory::default(),
                discovered: Vec::new(),
                playing: false,
                playhead_tick: 0,
                metronome_enabled: false,
                metronome_gain: 0.5,
                last_sync: SyncHints::NONE,
                scan: PluginScanStatus::Done,
                scans_started: 0,
            }
        }
    }

    impl LiveHostBackend for TestHost {
        fn project(&self) -> &Project {
            &self.project
        }

        fn discovered_plugins(&self) -> &[DiscoveredClapPlugin] {
            &self.discovered
        }

        fn plugin_scan_status(&self) -> PluginScanStatus {
            self.scan
        }

        fn start_plugin_scan(&mut self) -> bool {
            if self.scan == PluginScanStatus::Running {
                return false;
            }
            self.scan = PluginScanStatus::Running;
            self.scans_started += 1;
            true
        }

        fn selection(&self) -> (Option<u64>, Option<u64>) {
            (None, None)
        }

        fn runtime_status(&self) -> HostRuntimeStatus {
            HostRuntimeStatus {
                playing: self.playing,
                playhead_tick: self.playhead_tick,
                playhead_pos: self
                    .project
                    .signature_map()
                    .position(self.playhead_tick)
                    .to_string(),
                metronome_enabled: self.metronome_enabled,
                metronome_gain: self.metronome_gain,
                undo_depth: self.history.undo_len(),
                redo_depth: self.history.redo_labels(&self.project).len(),
                ..HostRuntimeStatus::default()
            }
        }

        fn list_slot_params(
            &mut self,
            track_id: u64,
            role: ClapPluginRole,
        ) -> Result<Vec<ParamDto>, String> {
            let cfg = project_slot_mut(&mut self.project, track_id, role)
                .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
            inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
                .ok_or_else(|| "only built-ins inspectable in headless test host".to_owned())
        }

        fn set_live_params(
            &mut self,
            track_id: u64,
            role: ClapPluginRole,
            updates: &[(u32, f64)],
        ) -> Result<(), String> {
            self.mutate_project(
                SyncHints::CLAP,
                "Co-Producer: set_plugin_params",
                Box::new(move |project, _focus| {
                    let cfg = project_slot_mut(project, track_id, role)
                        .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
                    let blob = update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, updates)
                        .ok_or_else(|| "unsupported plug-in".to_owned())?;
                    cfg.state_blob = blob.into();
                    Ok(Value::Null)
                }),
            )?;
            Ok(())
        }

        fn mutate_project(
            &mut self,
            sync: SyncHints,
            _label: &str,
            f: ProjectMutation<'_>,
        ) -> Result<Value, String> {
            let before = self.project.clone();
            let mut focus = None;
            match f(&mut self.project, &mut focus) {
                Ok(val) => {
                    self.project.normalize_derived_state();
                    if let Err(err) = self.project.validate_loop_budgets() {
                        self.project = before;
                        return Err(err);
                    }
                    // Mirror the live host's commit_edit behavior for no-op edits.
                    if self.project != before {
                        self.history.record_snapshot(&before);
                    }
                    self.last_sync = sync;
                    Ok(val)
                }
                Err(err) => {
                    self.project = before;
                    Err(err)
                }
            }
        }

        fn run_transport(&mut self, cmd: TransportCommand) -> Result<Value, String> {
            match cmd {
                TransportCommand::Play => self.playing = true,
                TransportCommand::Stop => {
                    self.playing = false;
                    self.playhead_tick = 0;
                }
                TransportCommand::Pause => self.playing = false,
                TransportCommand::TogglePlay => self.playing = !self.playing,
                TransportCommand::SeekTick(t) => self.playhead_tick = t,
                TransportCommand::SetLoopEnabled(en) => {
                    self.project.transport.loop_region.enabled = en
                }
                TransportCommand::SetMetronome { enabled, gain } => {
                    if let Some(e) = enabled {
                        self.metronome_enabled = e;
                    }
                    if let Some(g) = gain {
                        self.metronome_gain = g.clamp(0.0, 1.0);
                    }
                }
            }
            serde_json::to_value(self.runtime_status()).map_err(|e| e.to_string())
        }

        fn undo(&mut self) -> Result<Value, String> {
            let prev = self
                .history
                .undo(&self.project)
                .ok_or_else(|| "nothing to undo".to_owned())?;
            self.project = prev;
            Ok(json!({ "undone": true }))
        }

        fn redo(&mut self) -> Result<Value, String> {
            let next = self
                .history
                .redo(&self.project)
                .ok_or_else(|| "nothing to redo".to_owned())?;
            self.project = next;
            Ok(json!({ "redone": true }))
        }
    }

    #[test]
    fn drum_replacement_requires_opt_in_and_undo_restores_manual_midi() {
        let schema = crate::protocol::tool_definitions()
            .into_iter()
            .find(|tool| tool["name"] == "upsert_drum_pattern")
            .unwrap();
        assert_eq!(
            schema["inputSchema"]["properties"]["replace_modified_midi"]["default"],
            false
        );
        for plain in [false, true] {
            let mut host = TestHost::default();
            let track = host.project.add_track("Kit").unwrap();
            let id = if plain {
                host.project.add_clip(track, "Manual", 0, 3840).unwrap()
            } else {
                call_tool(
                    &mut host,
                    "upsert_drum_pattern",
                    &json!({
                        "track": track, "lanes": {"kick":"x..."}
                    }),
                )
                .unwrap()["clip_id"]
                    .as_u64()
                    .unwrap()
            };
            host.project.add_note(track, id, 72, 92, 200, 120).unwrap();
            let cc_id = host.project.allocate_id();
            let clip = host.project.clip_mut(track, id).unwrap();
            clip.control_events.push(daw_core::MidiControlPoint {
                id: cc_id,
                tick: 100,
                kind: daw_core::MidiControlKind::ControlChange(1),
                value: 45,
                channel: None,
            });
            clip.takes.push(daw_core::MidiTake {
                notes: clip.notes.clone(),
                control_events: clip.control_events.clone(),
                ..Default::default()
            });
            let before = host.project.clone();
            let depth = host.history.undo_len();
            let mut args = json!({"track":track, "clip_id":id, "lanes":{"snare":"....x"}});
            let err = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap_err();
            assert!(err.contains("replace_modified_midi"));
            assert_eq!(host.project, before);
            assert_eq!(host.history.undo_len(), depth);
            args["replace_modified_midi"] = json!(true);
            call_tool(&mut host, "upsert_drum_pattern", &args).unwrap();
            let replaced = host.project.clip(track, id).unwrap();
            assert!(replaced.pattern_in_sync());
            assert!(replaced.notes.iter().any(|n| n.pitch == 38));
            assert!(!replaced.notes.iter().any(|n| n.pitch == 72));
            assert_eq!(host.history.undo_len(), depth + 1);
            host.undo().unwrap();
            assert_eq!(host.project, before);
        }
    }

    #[test]
    fn drum_timing_is_reported_edited_and_kept_when_lanes_are_rewritten() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Kit").unwrap();
        let made = call_tool(
            &mut host,
            "upsert_drum_pattern",
            &json!({"track":track, "lanes":{"kick":"x...x...", "snare":"....x.......x..."}}),
        )
        .unwrap();
        let clip = made["clip_id"].as_u64().unwrap();
        let timing = |host: &mut TestHost| {
            let detail = call_tool(host, "get_clip_detail", &json!({"track":track})).unwrap();
            assert_eq!(detail["pattern"]["ticks_per_step"], 240);
            assert_eq!(detail["pattern"]["max_nudge_ticks"], 120);
            detail["pattern"]["timing"].clone()
        };
        assert_eq!(timing(&mut host), json!({}));

        // Lay the backbeat back without restating the snare.
        call_tool(
            &mut host,
            "upsert_drum_pattern",
            &json!({"track":track, "timing":{"snare":{"4":20, "12":20}}}),
        )
        .unwrap();
        assert_eq!(timing(&mut host), json!({"A":{"snare":{"4":20, "12":20}}}));
        let starts = |host: &TestHost| {
            let mut starts: Vec<u64> = host
                .project
                .clip(track, clip)
                .unwrap()
                .notes
                .iter()
                .map(|n| n.start_tick)
                .collect();
            starts.sort_unstable();
            starts
        };
        assert_eq!(starts(&host), [0, 960, 980, 2900]);

        // A hand-made push on the kick survives the agent rewriting that lane.
        let mut pattern = host
            .project
            .clip(track, clip)
            .unwrap()
            .pattern
            .as_deref()
            .cloned()
            .unwrap();
        let hit = pattern.hit(0, 0, 4).unwrap();
        pattern.set(0, 0, 4, Some(Hit { nudge: -30, ..hit }));
        assert!(host.project.update_pattern(track, clip, pattern));
        call_tool(
            &mut host,
            "upsert_drum_pattern",
            &json!({"track":track, "lanes":{"kick":"x...x...x...x..."}}),
        )
        .unwrap();
        assert_eq!(
            timing(&mut host),
            json!({"A":{"kick":{"4":-30}, "snare":{"4":20, "12":20}}})
        );

        // Step objects set or clear timing explicitly.
        call_tool(
            &mut host,
            "upsert_drum_pattern",
            &json!({"track":track, "lanes":{"kick":[
                {"step":0, "nudge":15}, {"step":4, "nudge":0}, {"step":8}
            ]}}),
        )
        .unwrap();
        assert_eq!(
            timing(&mut host),
            json!({"A":{"kick":{"0":15}, "snare":{"4":20, "12":20}}})
        );

        // Out-of-range or misplaced timing changes nothing.
        let before = host.project.clone();
        let depth = host.history.undo_len();
        for (args, expect) in [
            (
                json!({"lanes":{"kick":[{"step":0, "nudge":-1}]}}),
                "from 0 to 120",
            ),
            (
                json!({"lanes":{"kick":[{"step":4, "nudge":121}]}}),
                "from -120 to 120",
            ),
            (
                json!({"lanes":{"kick":[{"step":4, "nudge":2.5}]}}),
                "integer",
            ),
            (json!({"timing":{"snare":{"5":10}}}), "no hit"),
            (json!({"timing":{"snare":{"16":10}}}), "out of range"),
            (json!({"timing":{"snare":10}}), "must map"),
        ] {
            let mut args = args;
            args["track"] = json!(track);
            let err = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap_err();
            assert!(err.contains(expect), "{err}");
            assert_eq!(host.project, before);
            assert_eq!(host.history.undo_len(), depth);
        }

        // reset_timing puts the rewritten lane back on the grid only.
        call_tool(
            &mut host,
            "upsert_drum_pattern",
            &json!({"track":track, "reset_timing":true, "lanes":{"kick":"x...x..."}}),
        )
        .unwrap();
        assert_eq!(timing(&mut host), json!({"A":{"snare":{"4":20, "12":20}}}));
        host.undo().unwrap();
        assert_eq!(host.project, before);
    }

    #[test]
    fn identical_drum_retry_is_a_no_op_but_allows_loop_edits() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Kit").unwrap();
        let mut args = json!({"track":track, "lanes":{"kick":"x...x..."}});
        let first = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap();
        let before = host.project.clone();
        assert_eq!(
            call_tool(&mut host, "upsert_drum_pattern", &args).unwrap(),
            first
        );
        assert_eq!(host.project, before);
        assert_eq!(host.history.undo_len(), 1);
        args["looped"] = json!(true);
        args["clip_length"] = json!("2 bars");
        let updated = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap();
        assert_eq!(updated["looped"], true);
        assert_eq!(updated["length_ticks"], 7680);
        host.undo().unwrap();
        assert_eq!(host.project, before);
    }

    #[test]
    fn clear_requires_an_owned_clip_and_rolls_back_the_whole_batch() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Keys").unwrap();
        let clip = host.project.add_clip(track, "Empty", 0, 3840).unwrap();
        call_tool(
            &mut host,
            "write_midi_notes",
            &json!({
                "track":track, "clip_id":clip, "mode":"clear"
            }),
        )
        .unwrap();
        let before = host.project.clone();
        let depth = host.history.undo_len();
        for id in [9999, clip] {
            let err = call_tool(
                &mut host,
                "batch",
                &json!({"actions":[
                    {"tool":"create_track","args":{"name":"Beat"}},
                    {"tool":"write_midi_notes","args":{"track":"Beat", "mode":"clear","clip_id":id}}
                ]}),
            )
            .unwrap_err();
            assert!(err.contains(&format!("clip {id} not found")), "{err}");
            assert_eq!(host.project, before);
            assert_eq!(host.history.undo_len(), depth);
        }
    }

    #[test]
    fn invalid_partial_loop_edit_never_syncs_or_records_history() {
        let mut host = TestHost::default();
        call_tool(&mut host, "set_tempo_meter_loop", &json!({"loop_bars":4})).unwrap();
        let before = host.project.clone();
        let depth = host.history.undo_len();
        host.last_sync = SyncHints::NONE;
        for start in ["5.1.1", "6.1.1"] {
            let err = call_tool(
                &mut host,
                "set_tempo_meter_loop",
                &json!({"loop_start":start}),
            )
            .unwrap_err();
            assert!(err.contains("loop_end"));
            assert_eq!(host.project, before);
            assert_eq!(host.history.undo_len(), depth);
            assert_eq!(host.last_sync, SyncHints::NONE);
        }
    }

    #[test]
    fn release_regression_loop_speed_refusal_rolls_back_coproducer_batch() {
        let mut host = TestHost::default();
        let t = host.project.add_track("Drums").unwrap();
        let c = host.project.add_clip(t, "Pattern", 0, 3840).unwrap();
        host.project.set_clip_looped(t, c, true);
        host.project.resize_clip(t, c, 11_520);
        let a = host.project.add_note(t, c, 36, 96, 0, 120).unwrap();
        let b = host.project.add_note(t, c, 36, 96, 1_920, 120).unwrap();
        host.project.add_note(t, c, 38, 96, 960, 120).unwrap();
        let before = host.project.clone();
        let depth = host.history.undo_len();
        host.last_sync = SyncHints::NONE;
        let err = call_tool(
            &mut host,
            "batch",
            &json!({"actions":[
                {"tool":"create_track", "args":{"name":"Extra"}},
                {"tool":"transform_notes", "args":{"track":t,"clip_id":c,"note_ids":[a,b],"operation":"scale_time","num":2,"den":1}}
            ]}),
        ).unwrap_err();
        assert!(err.contains("loop cycle"), "{err}");
        assert_eq!(host.project, before);
        assert_eq!(host.history.undo_len(), depth);
        assert_eq!(host.last_sync, SyncHints::NONE);
    }

    #[test]
    fn clip_beats_follow_meter_changes_while_quarters_stay_fixed() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Keys").unwrap();
        host.project.signature_points = vec![
            daw_core::SignaturePoint {
                tick: 3840,
                signature: TimeSignature {
                    numerator: 6,
                    denominator: 8,
                },
            },
            daw_core::SignaturePoint {
                tick: 6720,
                signature: TimeSignature {
                    numerator: 2,
                    denominator: 2,
                },
            },
        ];
        let write = call_tool(
            &mut host,
            "write_midi_notes",
            &json!({
                "track":track, "clip_start":"2.1.1", "notes":[
                    {"pitch":60, "start":1, "duration":1},
                    {"pitch":64, "start":7, "duration":"1 beat"}
                ]
            }),
        )
        .unwrap();
        let id = write["clip_id"].as_u64().unwrap();
        let notes = &host.project.clip(track, id).unwrap().notes;
        assert_eq!((notes[0].start_tick, notes[0].duration_ticks), (480, 480));
        assert_eq!((notes[1].start_tick, notes[1].duration_ticks), (4800, 1920));
        call_tool(
            &mut host,
            "edit_midi_notes",
            &json!({
                "track":track, "all":true, "duration":0.5
            }),
        )
        .unwrap();
        let notes = &host.project.clip(track, id).unwrap().notes;
        assert_eq!(notes[0].duration_ticks, 240);
        assert_eq!(notes[1].duration_ticks, 960);
        let beat = call_tool(
            &mut host,
            "quantize_notes",
            &json!({"track":track, "grid":"beat"}),
        )
        .unwrap();
        assert_eq!(beat["moved"], 0);
        let quarter = call_tool(
            &mut host,
            "quantize_notes",
            &json!({"track":track, "grid":"1/4"}),
        )
        .unwrap();
        assert_eq!(quarter["grid"], "1/4");
        assert_eq!(quarter["moved"], 1);
        let detail = call_tool(&mut host, "get_clip_detail", &json!({"track":track})).unwrap();
        assert_eq!(detail["notes"][0]["start_tick"], 960);
        assert_eq!(detail["notes"][0]["local_bar_beat"], "1.3.1");
        assert_eq!(detail["notes"][1]["local_bar_beat"], "2.2.1");
        call_tool(
            &mut host,
            "transform_notes",
            &json!({"track":track, "operation":"chop", "step":0.25}),
        )
        .unwrap();
        let notes = &host.project.clip(track, id).unwrap().notes;
        assert_eq!(
            notes.iter().map(|n| n.duration_ticks).collect::<Vec<_>>(),
            [120, 120, 480, 480]
        );
    }

    #[test]
    fn off_grid_clip_position_round_trips_through_an_exact_edit() {
        let mut host = TestHost::default();
        let track = host.project.add_track("Keys").unwrap();
        call_tool(
            &mut host,
            "write_midi_notes",
            &json!({
                "track":track, "notes":[{"pitch":60, "start":"247t"},{"pitch":61,"start":"248t"}]
            }),
        )
        .unwrap();
        let args = json!({"track":track});
        let before = call_tool(&mut host, "get_clip_detail", &args).unwrap();
        let pos = &before["notes"][0]["local_bar_beat"];
        assert_eq!(pos, "1.1.2+7t");
        let edit = call_tool(
            &mut host,
            "edit_midi_notes",
            &json!({
                "track":track, "start_from":pos, "start_to":pos, "velocity":55
            }),
        )
        .unwrap();
        assert_eq!(edit["updated_count"], 1);
        let after = call_tool(&mut host, "get_clip_detail", &args).unwrap();
        assert_eq!(after["notes"][0]["start_tick"], 247);
        assert_eq!(after["notes"][0]["velocity"], 55);
        assert_eq!(after["notes"][1], before["notes"][1]);
    }

    #[test]
    fn batch_builds_beat_as_single_undo_step() {
        let mut host = TestHost::default();
        let initial_tracks = host.project.tracks.len();

        let batch = json!({
            "label": "92 BPM Trap Beat",
            "actions": [
                { "tool": "set_tempo_meter_loop", "args": { "bpm": 92.0, "loop_bars": 4 } },
                { "tool": "create_track", "args": { "name": "808 Kit", "plugin": "drums", "preset": "Punchy 808" } },
                {
                    "tool": "upsert_drum_pattern",
                    "args": {
                        "track": "808 Kit",
                        "length": 16,
                        "swing": { "closed_hat": 25 },
                        "lanes": {
                            "kick": "X..x..x...x.....",
                            "snare": "....X.......X...",
                            "closed_hat": "x.x.x.3.x.x.x.4."
                        }
                    }
                },
                { "tool": "create_track", "args": { "name": "Sub Bass", "plugin": "fm-keys", "preset": "Sub Bass" } },
                { "tool": "mount_plugin", "args": { "track": "Sub Bass", "slot": "effect", "plugin": "compressor" } },
                { "tool": "set_sidechain", "args": { "track": "Sub Bass", "effect_index": 0, "source_track": "808 Kit" } },
                {
                    "tool": "write_midi_notes",
                    "args": {
                        "track": "Sub Bass",
                        "notes": [
                            { "pitch": "C2", "start": "1.1.1", "duration": "1/2", "velocity": 110 },
                            { "pitch": "G1", "start": "2.1.1", "duration": "1/2", "velocity": 105 }
                        ]
                    }
                }
            ]
        });

        let res = call_tool_with_discovery(&mut host, "batch", &batch).unwrap();
        assert_eq!(res["count"], 7);
        assert_eq!(host.project.transport.bpm, 92.0);
        assert_eq!(host.project.tracks.len(), initial_tracks + 2);
        assert_eq!(host.history.undo_len(), 1);

        let kit = host
            .project
            .tracks
            .iter()
            .find(|t| t.name == "808 Kit")
            .unwrap();
        assert_eq!(kit.clips.len(), 1);
        assert!(kit.clips[0].pattern.is_some());
        assert!(!kit.clips[0].notes.is_empty());

        let bass = host
            .project
            .tracks
            .iter()
            .find(|t| t.name == "Sub Bass")
            .unwrap();
        assert_eq!(bass.clap_effects[0].sidechain_track_id, Some(kit.id));
        assert_eq!(bass.clips[0].notes.len(), 2);

        call_tool_with_discovery(&mut host, "undo", &json!({})).unwrap();
        assert_eq!(host.project.tracks.len(), initial_tracks);
    }

    #[test]
    fn edit_and_quantize_notes_and_partial_drum_pattern_update() {
        let mut host = TestHost::default();
        let batch = json!({
            "actions": [
                { "tool": "create_track", "args": { "name": "Kit", "plugin": "drums" } },
                { "tool": "upsert_drum_pattern", "args": { "track": "Kit", "lanes": { "kick": "x...x...x...x...", "snare": "....x.......x..." } } },
                { "tool": "create_track", "args": { "name": "Keys", "plugin": "fm-keys" } },
                {
                    "tool": "write_midi_notes",
                    "args": {
                        "track": "Keys",
                        "clip_name": "Chords",
                        "notes": [
                            { "pitch": "C4", "start": "50t", "duration": "1/4", "velocity": 90 },
                            { "pitch": "E4", "start": "1010t", "duration": "1/4", "velocity": 90 },
                            { "pitch": "G4", "start": "1900t", "duration": "1/4", "velocity": 90 }
                        ]
                    }
                }
            ]
        });
        call_tool_with_discovery(&mut host, "batch", &batch).unwrap();

        // Incremental drum pattern update preserves existing kick & snare when clear is omitted.
        call_tool_with_discovery(
            &mut host,
            "upsert_drum_pattern",
            &json!({ "track": "Kit", "lanes": { "closed_hat": "x.x.x.x.x.x.x.x." } }),
        )
        .unwrap();
        let kit = host
            .project
            .tracks
            .iter()
            .find(|t| t.name == "Kit")
            .unwrap();
        let pat = kit.clips[0].pattern.as_ref().unwrap();
        assert!(pat.hit(0, 0, 0).is_some(), "kick should be preserved");
        assert!(pat.hit(0, 1, 4).is_some(), "snare should be preserved");
        assert!(pat.hit(0, 2, 0).is_some(), "hat should be added");

        // Quantize Keys notes onto 1/16 grid (50 -> 0, 1010 -> 960, 1900 -> 1920).
        call_tool_with_discovery(
            &mut host,
            "quantize_notes",
            &json!({ "track": "Keys", "grid": "1/16", "strength": 1.0 }),
        )
        .unwrap();
        let detail =
            call_tool_with_discovery(&mut host, "get_clip_detail", &json!({ "track": "Keys" }))
                .unwrap();
        let notes = detail["notes"].as_array().unwrap();
        assert_eq!(notes[0]["start_tick"], 0);
        assert_eq!(notes[0]["local_bar_beat"], "1.1.1");
        assert_eq!(notes[1]["start_tick"], 960);
        assert_eq!(notes[2]["start_tick"], 1920);

        // Surgical edit_midi_notes: shift velocity on pitch_filter E4, delete G4.
        call_tool_with_discovery(
            &mut host,
            "edit_midi_notes",
            &json!({ "track": "Keys", "pitch_filter": "E4", "velocity": 64 }),
        )
        .unwrap();
        call_tool_with_discovery(
            &mut host,
            "edit_midi_notes",
            &json!({ "track": "Keys", "pitch_filter": "G4", "delete": true }),
        )
        .unwrap();
        let after =
            call_tool_with_discovery(&mut host, "get_clip_detail", &json!({ "track": "Keys" }))
                .unwrap();
        assert_eq!(after["notes"].as_array().unwrap().len(), 2);
        assert_eq!(after["notes"][1]["velocity"], 64);
    }

    fn write_test_stereo_wav(path: &Path, sample_rate: u32, left: &[f32], right: &[f32]) {
        let frames = left.len().min(right.len());
        let data_bytes = (frames * 4) as u32; // stereo 16-bit PCM
        let riff_size = 36 + data_bytes;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt chunk size
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM format
        bytes.extend_from_slice(&2_u16.to_le_bytes()); // stereo
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let ls = (left[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
            let rs = (right[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
            bytes.extend_from_slice(&ls.to_le_bytes());
            bytes.extend_from_slice(&rs.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn load_drum_rack_pad_and_bounce_analyze_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let kick_wav = dir.path().join("808_kick.wav");
        let sample_rate = 44_100_u32;
        let frames = 4410_usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                let t = i as f32 / sample_rate as f32;
                let env = (-t * 18.0).exp();
                (2.0 * std::f32::consts::PI * 65.0 * t).sin() * env * 0.85
            })
            .collect();
        write_test_stereo_wav(&kick_wav, sample_rate, &left, &left);

        let search_args = json!({ "query": "808 kick" });
        let search = search_sample_library(
            &[dir.path().to_path_buf()],
            &[],
            &[],
            search_args.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(search["count"], 1);

        let mut host = TestHost::default();
        let bounce_wav = dir.path().join("rack_mix.wav");
        let batch = json!({
            "actions": [
                { "tool": "set_tempo_meter_loop", "args": { "bpm": 120.0, "loop_bars": 1, "loop_enabled": true } },
                { "tool": "create_track", "args": { "name": "Custom Rack", "plugin": "drum-rack" } },
                { "tool": "load_drum_rack_pad", "args": { "track": "Custom Rack", "pad": "kick", "sample_path": kick_wav.display().to_string(), "gain_db": 0.0 } },
                { "tool": "upsert_drum_pattern", "args": { "track": "Custom Rack", "lanes": { "kick": "x...x...x...x..." } } }
            ]
        });
        call_tool_with_discovery(&mut host, "batch", &batch).unwrap();

        let report = call_tool_with_discovery(
            &mut host,
            "bounce_and_analyze",
            &json!({
                "range": "loop",
                "output_path": bounce_wav.display().to_string(),
                "analyze_tracks": true
            }),
        )
        .unwrap();
        assert!(report["mix"]["peak_amplitude"].as_f64().unwrap() > 0.1);
    }

    fn installed(count: usize) -> Vec<DiscoveredClapPlugin> {
        (0..count)
            .map(|i| {
                let (id, path) = match i % 3 {
                    0 => (format!("com.example.p{i}"), format!("/clap/p{i}.clap")),
                    1 => (format!("vst3:{i:032X}"), format!("/vst3/P{i}.vst3")),
                    _ => (format!("lv2:urn:example:p{i}"), format!("/lv2/p{i}.lv2")),
                };
                DiscoveredClapPlugin {
                    path: PathBuf::from(path),
                    id,
                    name: format!("Plug {i}"),
                    vendor: None,
                    version: None,
                    description: None,
                    features: vec!["audio-effect".to_owned()],
                    is_instrument: false,
                    is_effect: true,
                    has_sidechain: false,
                }
            })
            .collect()
    }

    #[test]
    fn list_plugins_starts_one_scan_pages_and_filters_by_format() {
        let mut host = TestHost {
            discovered: installed(150),
            scan: PluginScanStatus::NotRun,
            ..TestHost::default()
        };
        let first = call_tool(&mut host, "list_plugins", &json!({})).unwrap();
        assert_eq!(first["scan"], "running");
        assert!(first["note"].is_string(), "{first}");
        assert_eq!(host.scans_started, 1);
        assert_eq!(first["count"], 162, "12 built-ins and 150 installed");
        assert_eq!(first["returned"], 100);
        assert_eq!(first["next_offset"], 100);
        let entry = &first["plugins"][12];
        assert_eq!(entry["format"], "CLAP", "{entry}");
        assert!(entry.get("bundle_path").is_none() && entry.get("vendor").is_none());

        // A running scan is not started again.
        call_tool(&mut host, "list_plugins", &json!({})).unwrap();
        assert_eq!(host.scans_started, 1);

        host.scan = PluginScanStatus::Done;
        let rest = call_tool(&mut host, "list_plugins", &json!({ "offset": 100 })).unwrap();
        assert_eq!(rest["returned"], 62);
        assert!(rest.get("next_offset").is_none() && rest.get("note").is_none());
        assert_eq!(rest["scan"], "done");

        let lv2 = call_tool(&mut host, "list_plugins", &json!({ "format": "lv2" })).unwrap();
        assert_eq!(lv2["count"], 50);
        assert!(
            lv2["plugins"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["format"] == "LV2")
        );

        call_tool(&mut host, "list_plugins", &json!({ "rescan": true })).unwrap();
        assert_eq!(host.scans_started, 2, "rescan starts a new scan");
    }

    #[test]
    fn plugin_params_filter_and_page_and_set_echoes_only_what_changed() {
        let mut host = TestHost::default();
        call_tool(
            &mut host,
            "create_track",
            &json!({ "name": "Keys", "plugin": "fm-keys" }),
        )
        .unwrap();
        let all = call_tool(&mut host, "list_plugin_params", &json!({ "track": "Keys" })).unwrap();
        let total = all["count"].as_u64().unwrap();
        assert!(total > 3, "{all}");
        let page = call_tool(
            &mut host,
            "list_plugin_params",
            &json!({ "track": "Keys", "limit": 2, "offset": 1 }),
        )
        .unwrap();
        assert_eq!(page["returned"], 2);
        assert_eq!(page["next_offset"], 3);
        assert_eq!(page["params"][0]["id"], all["params"][1]["id"]);

        let name = all["params"][0]["name"].as_str().unwrap().to_owned();
        let found = call_tool(
            &mut host,
            "list_plugin_params",
            &json!({ "track": "Keys", "query": name.to_uppercase() }),
        )
        .unwrap();
        assert!(found["params"].as_array().unwrap().iter().all(|p| {
            p["name"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains(&name.to_lowercase())
        }));

        let min = all["params"][0]["min"].as_f64().unwrap();
        let max = all["params"][0]["max"].as_f64().unwrap();
        let target = min + (max - min) * 0.5;
        let set = call_tool(
            &mut host,
            "set_plugin_params",
            &json!({ "track": "Keys", "params": { name.clone(): target } }),
        )
        .unwrap();
        let echoed = set["params"].as_array().unwrap();
        assert_eq!(echoed.len(), 1, "only the changed parameter: {set}");
        assert_eq!(echoed[0]["name"], name.as_str());
        let applied = set["updated"][0]["value"].as_f64().unwrap();
        assert!(
            (echoed[0]["value"].as_f64().unwrap() - applied).abs() < 1e-3,
            "{set}"
        );
    }
}
