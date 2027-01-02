//! Backend-agnostic OverDAW MCP tool & resource engine.
//!
//! All musical mutations run through [`LiveHostBackend::mutate_project`] so the
//! live desktop app can wrap each tool call (or `batch` call) in a single
//! `UndoHistory` step and push targeted engine syncs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use daw_core::steps::{Hit, MAX_CHAIN, PITCHES, Pattern};
use daw_core::time::snap_tick_with_swing;
use daw_core::{
    AdsrParams, ClapPluginConfig, DecodedAudio, FilterParams, GridDivision, MASTER_BUS_ID,
    MAX_TRACK_EFFECTS, Project, TimeSignature, Track, TrackKind, Waveform,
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
    ParamDto, apply_builtin_preset, build_plugin_catalog, find_builtin_info,
    inspect_builtin_params, resolve_param_updates, resolve_plugin_config,
    update_builtin_state_blob,
};

mod arrangement;
mod mixing;
mod performance;
pub(crate) use performance::schema as performance_schema;
mod sound_design;
pub use arrangement::master_path;
pub(crate) use arrangement::{
    fader_may_open_during, master_path_during, pre_fader_master_path_during,
};
pub(crate) use sound_design::schema as sound_design_schema;
mod beat_report;
pub(crate) use beat_report::review::review_events;
#[cfg(test)]
pub(crate) use beat_report::review::score_cues;
pub(crate) use beat_report::{WARNING_CODES, for_bounce as beat_report_for_bounce};
mod clip_placement;
mod context;
pub(crate) use context::{RouteSpans, master_route_spans};
pub mod eval;
mod expression;
pub mod headless;
mod interchange;
mod orientation;
mod phrases;
mod preview;
mod production;
mod sample_describe;
mod sample_search;
mod takes;
mod timeline_audio;
pub use preview::{
    BatchPreview, ChangeKind, DirectionRepair, MusicalGoal, MusicalIntent, PreviewChange,
    accept_preview, accept_reviewed_preview,
};
pub use preview::{
    DirectionPart, MidiVoice, NoteRemap, PartNote, PhraseNote, Preserve, Refinement, RoleOverride,
    SessionMemory, discard_preview, phrase_feedback, select_preview, stage_combination,
};
pub use sample_search::{search_sample_library, search_sample_library_cancellable};

/// Engine subsystems invalidated by a project mutation (the shared flags
/// every edit host uses).
pub use daw_core::EditSync;

/// Where the host's search for installed plug-ins stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginScanStatus {
    /// Nothing has been scanned this session: only built-ins are known.
    NotRun,
    Running,
    Done,
}

impl PluginScanStatus {
    fn label(self) -> &'static str {
        match self {
            Self::NotRun => "not_run",
            Self::Running => "running",
            Self::Done => "done",
        }
    }
}

/// `list_plugins` returns at most this many entries unless asked for more.
const DEFAULT_PLUGIN_PAGE: usize = 100;
/// The most entries one `list_plugins` call returns.
const MAX_PLUGIN_PAGE: usize = 500;
/// Maximum actions processed or preloaded for a single Co-Producer batch.
pub const MAX_BATCH_ACTIONS: usize = 128;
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
    pub audio_configured: bool,
    pub stream_state: Option<&'static str>,
    pub stream_errors: u64,
    pub last_stream_error: Option<String>,
    pub last_callback_age_ms: Option<u64>,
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

/// Every undo step the Co-Producer records starts with this, so the
/// host can tell the Co-Producer's own steps from the user's when MCP asks
/// to undo or redo.
pub const EDIT_LABEL_PREFIX: &str = "Co-Producer: ";

/// Whether an undo-history label names a step the Co-Producer made.
#[must_use]
pub fn is_coproducer_label(label: &str) -> bool {
    label.starts_with(EDIT_LABEL_PREFIX)
}

/// Host abstraction implemented by `DawApp` (live GUI) and in-memory test harnesses.
pub trait LiveHostBackend {
    fn project(&self) -> &Project;
    /// Session-local baselines, proposal alternatives and receipts.
    fn memory(&mut self) -> &mut SessionMemory;
    fn session_access(&self) -> Value {
        json!({"read_only":false,"recording":false})
    }
    /// Read the native recorder without opening any audio or MIDI resources.
    fn recording_status(&self, _offset: usize, _limit: usize) -> Result<Value, String> {
        Err("Recording status requires a live desktop session".into())
    }
    fn edit_blocker(&self) -> Option<String> {
        None
    }
    fn batch_preview(&mut self) -> &mut Option<BatchPreview>;
    fn supports_direction_intent(&self) -> bool {
        false
    }
    /// Desktop render progress, independent of whether the caller can commit.
    fn preview_verification(&self, _id: &str) -> Option<Value> {
        None
    }
    /// Live hosts may require an offline range check before approval.
    fn check_preview_apply(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }
    /// Document generation and history revision, independent of playback.
    fn edit_revision(&self) -> (u64, u64);
    /// Fold unsnapshotted device changes into the comparison baseline.
    fn prepare_preview(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Snapshot read-only analysis without granting edit permission.
    fn prepare_analysis(&mut self) -> Result<(), String> {
        self.prepare_preview()
    }
    /// Lets checks measure other companies' plug-ins. Hosts that can't keep
    /// a failing plug-in away from themselves offer none.
    fn outside_renderer(&self) -> Option<Arc<dyn crate::analysis::outside::OutsideRenderer>> {
        None
    }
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
    /// Apply the resolved values and lane changes in one undoable edit.
    fn set_live_params(&mut self, edit: &PluginParamEdit) -> Result<(), String>;
    fn mutate_project(
        &mut self,
        sync: EditSync,
        label: &str,
        f: ProjectMutation<'_>,
    ) -> Result<Value, String>;
    fn run_transport(&mut self, cmd: TransportCommand) -> Result<Value, String>;
    fn undo(&mut self) -> Result<Value, String>;
    fn redo(&mut self) -> Result<Value, String>;
    fn project_path(&self) -> Option<&Path> {
        None
    }
    fn decode_sample_file(
        &mut self,
        path: &Path,
        max_frames: usize,
    ) -> Result<Arc<DecodedAudio>, String> {
        daw_engine::audio_file::decode_audio_file_limited(path, max_frames)
            .map_err(|err| format!("failed to decode sample {}: {err}", path.display()))
    }
    fn search_samples(&self, args: &Map<String, Value>) -> Result<Value, String> {
        search_sample_library(&[], &[], &[], args)
    }
    fn bounce_and_analyze(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let path = self.project_path().map(Path::to_path_buf);
        bounce_and_analyze_project(self.project(), path.as_deref(), args)
    }
    /// The latest bounce of the open song. Hosts that bounce on the request
    /// itself hand the report straight back, so they keep none.
    fn last_bounce(&mut self) -> Result<Value, String> {
        Err(
            "This host returns each bounce report directly; there is no background bounce to read"
                .into(),
        )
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
    crate::validate::validate_rpc_args(name, args_obj)?;
    let canonical = crate::validate::canonical_tool_args(name, args_obj);
    let args_obj = canonical.as_ref().unwrap_or(args_obj);
    match name {
        "get_overdaw_context" if args_obj.is_empty() => Ok(orientation::read(host)),
        "get_overdaw_context" => Err("get_overdaw_context takes no arguments".into()),
        "session_journal" => crate::journal::request(host, args_obj),
        "inspect_midi_file" | "import_midi_clip" | "export_midi_clip" => {
            interchange::run(host, name, args_obj)
        }
        "get_musical_context" => context::read(host, args_obj),
        "get_scale_tones"|"suggest_phrase_contour"=>phrases::suggest(host.project(),args_obj, name=="suggest_phrase_contour"),
        "analyze_motifs" | "analyze_energy_curve" | "analyze_song_structure" | "plan_arrangement" | "get_musical_memory" => arrangement::song::read(host,name,args_obj),
        "develop_motif" => arrangement::song::develop(host,args_obj),
        "critique_performance" | "compare_alternatives" | "refine_performance" => Err(crate::protocol::recovery("unsupported_host","Prepare a desktop comparison with compare_all:true first.",None)),
        "list_sections" => arrangement::read(host.project(), args_obj),
        "analyze_harmony" => context::harmony(host.project(), args_obj),
        "beat_report" => beat_report::report(host.project(), args_obj),
        "revise_dynamics"=>preview::constraints::dynamics(host,args_obj),
        "get_preview_status" => preview::status(host, args_obj),
        "discard_preview" => {
            let id = preview::required_id(args_obj)?;
            discard_preview(host, id)?;
            Ok(json!({"status":"discarded","preview_id":id}))
        }
        "apply_preview" => {
    let codes:Vec<String>=serde_json::from_value(args_obj.get("override_codes").cloned().unwrap_or(json!([]))).map_err(|_|"override_codes needs a list of approved codes")?;
    accept_reviewed_preview(host,preview::required_id(args_obj)?,&codes)
},
        "combine_directions" => Err(crate::protocol::recovery("unsupported_host","Combining directions requires the desktop comparison.",None)),
        "audition_preview" | "compare_reference" => Err(crate::protocol::recovery("unsupported_host","Audition requires the desktop audio worker",None)),
        "get_recording_status" => takes::recording_status(host, args_obj),
        "list_clip_takes" => takes::list(host.project(), args_obj),
        "list_midi_expression" => expression::list(host.project(), args_obj),
        "get_clip_edit_scope" => clip_placement::scope(host.project(), args_obj),
        // A standalone request stages, never publishes. It uses exactly the same
        // stale-preview / recording / write-access guards as a take in a batch.
        "choose_clip_take" | "edit_midi_expression" | "write_pitch_glide" | "load_sampler_instrument" | "place_arrangement_clips" => handle_batch(
            host,
            json!({"dry_run":true,"keep_previous":true,
            "label":match name {"choose_clip_take"=>"Choose recorded take","edit_midi_expression"=>"Edit MIDI expression","write_pitch_glide"=>"Write pitch glide","load_sampler_instrument"=>"Load chromatic sample",_=>"Place arrangement clips"},"actions":[{"tool":name,"args":args_obj}]})
            .as_object()
            .unwrap(),
        ),
        "get_session_overview" => Ok(build_session_overview(host)),
        "get_clip_detail" => get_clip_detail(host.project(), args_obj),
        "list_plugins" => Ok(list_plugins(host, args_obj)),
        "get_live_meters" => serde_json::to_value(host.runtime_status()).map_err(|e| e.to_string()),
        "list_plugin_params" => list_plugin_params(host, args_obj),
        "set_plugin_params" => set_plugin_params(host, args_obj),
        "search_samples" => {
            let result = host.search_samples(args_obj)?;
            host.memory().remember_sample_search(&result);
            Ok(result)
        }
        "get_audio_clip_detail" => timeline_audio::inspect(host.project(), args_obj),
        "analyze_mix" | "bounce_and_analyze" => host.bounce_and_analyze(args_obj),
        "sound_design" => sound_design::request(host,args_obj),
        "listen_to_preview" | "listen_to_track" | "listen_to_project" => Err(crate::protocol::recovery("unsupported_host","Audio sharing requires the desktop and explicit permission",None)),
        // Reached inside other tools only. protocol::view_response draws it.
        "view_audio" => Err("Call view_audio on its own".into()),
        "analyze_performance" => {
            if args_obj.contains_key("version") || args_obj.contains_key("preview_id") { return Err(crate::protocol::recovery("unsupported_host","For preview analysis supply preview_id and version on desktop",None)); }
            let id=args_obj.get("job_id").and_then(Value::as_str).ok_or("Supply job_id")?;
            let track=args_obj.get("track").and_then(Value::as_u64);
            Ok(crate::analysis::jobs::excerpt(host,id,track)?.measurements())
        }
        "stage_performance" | "stage_ensemble" => performance::stage(host,name,args_obj),
        "stage_mix" => mixing::stage(host,args_obj),
        "analysis_job" => crate::analysis::jobs::request(host,args_obj),
        "get_last_bounce" => host.last_bounce(),
        "transport" => handle_transport(host, args_obj),
        "undo" => host.undo(),
        "redo" => host.redo(),
        "batch" => handle_batch(host, args_obj),
        _ => {
            if !supports_batch_action(name) {
                return Err(format!("unknown tool {name:?}"));
            }
            let mut decoded_samples = HashMap::new();
            if matches!(name, "load_drum_rack_pad" | "place_audio_sample") {
                predecode_sample(host, name, args_obj, &mut decoded_samples)?;
            }
            let sync = sync_for_action(name);
            let label = format!("{EDIT_LABEL_PREFIX}{name}");
            let name_owned = name.to_owned();
            let args_cloned = args_obj.clone();
            host.mutate_project(
                sync,
                &label,
                Box::new(move |project, focus| {
                    apply_single_action(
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
        "create_track" | "mount_plugin" | "load_drum_rack_pad" | "set_sidechain" => {
            crate::validate::validate_rpc_args(name, args_obj)?;
            let canonical = crate::validate::canonical_tool_args(name, args_obj);
            let args_obj = canonical.as_ref().unwrap_or(args_obj);
            let discovered = host.discovered_plugins().to_vec();
            let mut decoded_samples = HashMap::new();
            if matches!(name, "load_drum_rack_pad" | "place_audio_sample") {
                predecode_sample(host, name, args_obj, &mut decoded_samples)?;
            }
            let sync = sync_for_action(name);
            let label = format!("{EDIT_LABEL_PREFIX}{name}");
            let name_owned = name.to_owned();
            let args_cloned = args_obj.clone();
            host.mutate_project(
                sync,
                &label,
                Box::new(move |project, focus| {
                    apply_single_action(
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

/// Decode a single URI-template component, after splitting its path so an
/// encoded slash in a name cannot turn into a different resource route.
fn resource_name(segment: &str) -> Result<std::borrow::Cow<'_, str>, String> {
    percent_encoding::percent_decode_str(segment)
        .decode_utf8()
        .map_err(|_| {
            "invalid UTF-8 in the resource name; use a UTF-8 percent-encoded name or ID".into()
        })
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
            map.insert(
                "track".to_owned(),
                Value::String(resource_name(track_str)?.into_owned()),
            );
            map.insert(
                "clip".to_owned(),
                Value::String(resource_name(clip_str)?.into_owned()),
            );
            return get_clip_detail(host.project(), &map);
        }
        let track_id = resolve_track_id_str(host.project(), &resource_name(rest)?)?;
        let project = host.project();
        let meter = project.signature_map();
        let track = project
            .track(track_id)
            .ok_or_else(|| format!("track {track_id} not found"))?;
        return Ok(summarize_track(host.project(), track, &meter));
    }
    Err(format!("unknown resource URI: {uri:?}"))
}

fn batch_error(index: usize, tool: &str, key: &str, message: &str) -> String {
    let detail = serde_json::from_str::<Value>(message).unwrap_or_default();
    let message = detail["message"].as_str().unwrap_or(message);
    let key = if key.is_empty() {
        detail["field"].as_str().unwrap_or(key)
    } else {
        key
    };
    let key = if key.is_empty() && message.starts_with("track ID") {
        "track"
    } else {
        key
    };
    let mut path = format!("actions[{index}].args");
    if !key.is_empty() {
        path.push('.');
        path.push_str(key);
    }
    json!({"code":"invalid_action","action":index+1,"tool":tool,"path":path,"message":message,"hint":"Correct this action and resubmit the batch. No edits were committed."}).to_string()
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
    if actions.len() > MAX_BATCH_ACTIONS {
        return Err(format!(
            "batch `actions` exceeds the limit of {MAX_BATCH_ACTIONS} actions"
        ));
    }
    let dry_run = match args.get("dry_run") {
        None => false,
        Some(value) => value.as_bool().ok_or("batch `dry_run` must be a boolean")?,
    };
    let preserve = if let Some(v) = args.get("preserve") {
        if !dry_run {
            return Err("preserve requires dry_run:true".into());
        }
        let locks: preview::constraints::Preserve =
            serde_json::from_value(v.clone()).map_err(|e| {
                crate::protocol::recovery(
                    "invalid_argument",
                    format!("Invalid preserve: {e}"),
                    Some("preserve"),
                )
            })?;
        if locks.empty() {
            return Err(crate::protocol::recovery(
                "invalid_argument",
                "Provide track_ids or ranges to preserve.",
                Some("preserve"),
            ));
        }
        locks
    } else {
        Default::default()
    };
    let policy = if let Some(codes) = args.get("block_new_codes") {
        if !dry_run {
            return Err("block_new_codes requires dry_run:true".into());
        }
        let codes: preview::Policy = serde_json::from_value(codes.clone())
            .map_err(|_| "Expected a list of warning codes")?;
        if let Some(unknown) = codes
            .iter()
            .find(|code| !WARNING_CODES.contains(&code.as_str()))
        {
            return Err(format!(
                "Unknown block_new_codes warning {unknown:?}; supported codes: {}",
                WARNING_CODES.join(", ")
            ));
        }
        codes
    } else {
        Default::default()
    };
    let intent: Vec<MusicalIntent> = if let Some(value) = args.get("intent") {
        if !dry_run || !host.supports_direction_intent() {
            return Err(crate::protocol::recovery(
                if host.supports_direction_intent() {
                    "invalid_argument"
                } else {
                    "unsupported_host"
                },
                "Musical intent requires a desktop dry run and a verified audition.",
                Some("intent"),
            ));
        }
        let goals: Vec<MusicalIntent> = serde_json::from_value(value.clone())
            .map_err(|e| format!("Invalid musical intent: {e}"))?;
        if !(1..=16).contains(&goals.len()) {
            return Err("Supply 1 to 16 musical goals.".into());
        }
        goals
    } else {
        Vec::new()
    };
    if let Some(id) = args.get("preview_id") {
        if dry_run {
            return Err("preview_id cannot be used with dry_run".into());
        }
        let id = id.as_str().ok_or("preview_id must be a string")?;
        return preview::apply_batch_preview(host, id, actions);
    }
    if !dry_run && host.batch_preview().is_some() {
        return Err("A batch preview is pending. Supply its preview_id and original actions or request a fresh dry_run.".into());
    }
    if dry_run {
        host.prepare_preview()?;
    }
    let mut combined_sync = EditSync::NONE;
    let mut parsed_actions = Vec::with_capacity(actions.len());
    for (idx, item) in actions.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| batch_error(idx, "", "", "Expected an object"))?;
        let tool = obj
            .get("tool")
            .and_then(Value::as_str)
            .ok_or_else(|| batch_error(idx, "", "", "Missing tool name"))?;
        let mut tool_args = match obj.get("args") {
            Some(Value::Object(args)) => args.clone(),
            None => Map::new(),
            _ => return Err(batch_error(idx, tool, "", "Expected an arguments object")),
        };
        if matches!(
            tool,
            "choose_clip_take"
                | "edit_midi_expression"
                | "write_pitch_glide"
                | "load_sampler_instrument"
                | "place_arrangement_clips"
        ) && !dry_run
        {
            return Err(batch_error(
                idx,
                tool,
                "",
                "This change requires a dry_run and acceptance of its preview_id.",
            ));
        }
        if !supports_batch_action(tool) {
            return Err(batch_error(
                idx,
                tool,
                "",
                "This tool cannot run inside batch",
            ));
        }
        crate::validate::validate_batch_action_args(tool, &tool_args)
            .map_err(|e| batch_error(idx, tool, "", &e))?;
        crate::validate::canonicalize_tool_args(tool, &mut tool_args);
        combined_sync.merge(sync_for_action(tool));
        parsed_actions.push((tool.to_owned(), tool_args));
    }
    let discovered = host.discovered_plugins().to_vec();
    let mut decoded_samples = HashMap::new();
    for (idx, (tool, tool_args)) in parsed_actions.iter().enumerate() {
        if matches!(
            tool.as_str(),
            "load_drum_rack_pad" | "place_audio_sample" | "load_sampler_instrument"
        ) {
            predecode_sample(host, tool, tool_args, &mut decoded_samples)
                .map_err(|e| batch_error(idx, tool, "sample_path", &e))?;
        }
    }
    let label = args
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{EDIT_LABEL_PREFIX}{s}"))
        .unwrap_or_else(|| {
            format!(
                "{EDIT_LABEL_PREFIX}batch ({} actions)",
                parsed_actions.len()
            )
        });

    let alternative = args
        .get("keep_previous")
        .map(|v| v.as_bool().ok_or("keep_previous must be boolean"))
        .transpose()?
        .unwrap_or(false);
    let execute = move |project: &mut Project,
                        focus: &mut Option<(u64, Option<u64>)>,
                        roles: &mut preview::Roles| {
        let mut results = Vec::with_capacity(parsed_actions.len());
        for (index, (tool, original)) in parsed_actions.iter().enumerate() {
            let mut tool_args = original.clone();
            for (key, value) in &mut tool_args {
                if let Some(path) = value.get("from_action").and_then(Value::as_str) {
                    let resolved = path.split_once('/').and_then(|(n, ptr)| {
                        let i = n.parse::<usize>().ok()?.checked_sub(1)?;
                        let row: &Value = results.get(i)?;
                        row["result"]
                            .pointer(&format!("/{ptr}"))
                            .filter(|v| v.is_u64())
                    });
                    *value = resolved
                        .ok_or_else(|| {
                            batch_error(
                                index,
                                tool,
                                key,
                                "Expected a numeric ID from an earlier action",
                            )
                        })?
                        .clone();
                }
            }
            crate::validate::validate_tool_args(tool, &tool_args)
                .map_err(|e| batch_error(index, tool, "", &e))?;
            // Live runs report a no-op too; it used to be flagged only in dry runs,
            // so an applied action that changed nothing looked like a real edit.
            let before = project.clone();
            let res = apply_project_action(
                project,
                tool,
                &tool_args,
                &discovered,
                &decoded_samples,
                focus,
                roles,
            )
            .map_err(|e| batch_error(index, tool, "", &e))?;
            let mut row = json!({ "tool": tool, "result": res });
            if let Some(reason) = no_change_reason(tool, &before, project, &row["result"]) {
                row["skipped"] = json!(reason);
            }
            results.push(row);
        }
        Ok(json!({"ok": true, "count": results.len(), "results": results}))
    };
    if dry_run {
        let description = args
            .get("description")
            .map(|v| {
                v.as_str()
                    .filter(|s| s.len() <= 1024)
                    .ok_or("description must be up to 1024 bytes")
            })
            .transpose()?
            .unwrap_or_default();
        return preview::stage(
            host,
            actions,
            combined_sync,
            label,
            alternative,
            preview::Brief {
                preserve,
                policy,
                description: description.into(),
                intent,
            },
            execute,
        );
    }
    host.mutate_project(
        combined_sync,
        &label,
        Box::new(move |p, f| execute(p, f, &mut Default::default())),
    )
}

/// Additional media needed for racks created before pad references
/// stored their frame counts. Desktop decodes these on the sample worker.
pub fn unmeasured_rack_paths(project: &Project, args: &Map<String, Value>) -> Vec<String> {
    let Some(cfg) = resolve_track_id(project, args, "track")
        .ok()
        .and_then(|id| project.track(id))
        .and_then(|t| t.clap_instrument.as_ref())
        .filter(|c| c.plugin_id == DRUM_RACK_ID)
    else {
        return Vec::new();
    };
    let replaced = args.get("pad").and_then(|p| resolve_drum_rack_pad(p).ok());
    daw_engine::sample_refs::unmeasured_pad_refs(&cfg.state_blob)
        .into_iter()
        .filter(|(i, _)| Some(*i) != replaced)
        .map(|(_, r)| r.path)
        .collect()
}

fn predecode_sample(
    host: &mut impl LiveHostBackend,
    tool: &str,
    args: &Map<String, Value>,
    decoded: &mut HashMap<String, Arc<DecodedAudio>>,
) -> Result<(), String> {
    if let Some(reason) = host.edit_blocker() {
        return Err(reason);
    }
    let timeline = matches!(tool, "place_audio_sample" | "load_sampler_instrument");
    let (path, limit) = if timeline {
        (
            host.memory().timeline_sample_path(args)?,
            if tool == "load_sampler_instrument" {
                daw_plugins::sampler::MAX_SAMPLE_FRAMES
            } else {
                MAX_RACK_TOTAL_FRAMES
            },
        )
    } else {
        if args.get("clear").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        let Some(p) = args
            .get("sample_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        (p, MAX_PAD_FRAMES)
    };
    if !timeline {
        for other in unmeasured_rack_paths(host.project(), args) {
            decode_once(host, &other, MAX_PAD_FRAMES, decoded)?;
        }
    }
    decode_once(host, path, limit, decoded)
}

fn decode_once(
    host: &mut impl LiveHostBackend,
    path: &str,
    limit: usize,
    decoded: &mut HashMap<String, Arc<DecodedAudio>>,
) -> Result<(), String> {
    if let Some(audio) = decoded.get(path) {
        if audio.frame_count() > limit {
            return Err("Sample exceeds this destination's frame limit".into());
        }
        return Ok(());
    }
    if decoded.len() >= daw_plugins::PAD_COUNT {
        return Err("Too many distinct samples in one request".into());
    }
    let used = decoded.values().map(|a| a.frame_count()).sum::<usize>();
    let allowed = limit.min(MAX_RACK_TOTAL_FRAMES.saturating_sub(used));
    if allowed == 0 {
        return Err("Combined sample frame budget exceeded".into());
    }
    let audio = host.decode_sample_file(Path::new(path), allowed)?;
    if audio.frame_count() > allowed {
        return Err("Combined or per-file sample frame budget exceeded".into());
    }
    decoded.insert(path.to_owned(), audio);
    Ok(())
}

/// Why an action that succeeded changed nothing, or `None` if it changed
/// the project.
fn no_change_reason(
    tool: &str,
    before: &Project,
    after: &Project,
    detail: &Value,
) -> Option<&'static str> {
    if daw_core::edit::undoable_change(before, after) {
        return None;
    }
    Some(
        if detail["matched_count"] == 0 || detail["considered"] == 0 || detail["deleted_count"] == 0
        {
            "No notes matched the selection"
        } else if tool == "quantize_notes" {
            "No notes moved at this grid and strength"
        } else {
            "No change to the current settings or content"
        },
    )
}

/// Runs one project action outside `batch`, flagging a no-op the same way.
fn apply_single_action(
    project: &mut Project,
    name: &str,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
    decoded_samples: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let before = project.clone();
    let mut value = apply_project_action(
        project,
        name,
        args,
        discovered,
        decoded_samples,
        focus,
        &mut Default::default(),
    )?;
    if let Some(reason) = no_change_reason(name, &before, project, &value)
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert("skipped".into(), json!(reason));
    }
    Ok(value)
}

pub(crate) fn supports_batch_action(name: &str) -> bool {
    matches!(
        name,
        "edit_arrangement"
            | "duplicate_section"
            | "edit_clips"
            | "edit_audio_clips"
            | "edit_automation"
            | "edit_drum_hits"
            | "apply_groove"
            | "choose_clip_take"
            | "edit_midi_expression"
            | "write_pitch_glide"
            | "load_sampler_instrument"
            | "place_arrangement_clips"
            | "mix_snapshot"
            | "create_track"
            | "set_track_mix"
            | "delete_track"
            | "mount_plugin"
            | "load_drum_rack_pad"
            | "place_audio_sample"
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

fn sync_for_action(name: &str) -> EditSync {
    match name {
        "edit_arrangement" | "duplicate_section" => {
            EditSync::TEMPO | EditSync::TRACKS | EditSync::SEQUENCE | EditSync::AUDIO
        }
        "edit_clips" | "edit_drum_hits" | "apply_groove" => EditSync::SEQUENCE,
        "edit_audio_clips" | "place_audio_sample" => EditSync::AUDIO,
        "edit_midi_expression" | "write_pitch_glide" => EditSync::SEQUENCE,
        "choose_clip_take" | "place_arrangement_clips" => EditSync::AUDIO | EditSync::SEQUENCE,
        "set_track_mix" | "edit_automation" | "mix_snapshot" => {
            EditSync::TRACKS | EditSync::SEQUENCE
        }
        "create_track" | "delete_track" | "set_synth_patch" => EditSync::TRACKS,
        "mount_plugin" | "set_plugin_params" | "set_sidechain" => EditSync::PLUGINS,
        "load_drum_rack_pad" | "load_sampler_instrument" => EditSync::CLAP | EditSync::SEQUENCE,
        "set_tempo_meter_loop" => EditSync::TEMPO | EditSync::TRACKS,
        "upsert_drum_pattern"
        | "write_midi_notes"
        | "edit_midi_notes"
        | "quantize_notes"
        | "transform_notes" => EditSync::SEQUENCE,
        _ => EditSync::NONE,
    }
}

fn apply_project_action(
    project: &mut Project,
    name: &str,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
    decoded_samples: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
    roles: &mut preview::Roles,
) -> Result<Value, String> {
    match name {
        "edit_arrangement" | "duplicate_section" => {
            production::arrange(project, args, name == "duplicate_section")
        }
        "edit_clips" | "edit_audio_clips" => {
            production::clips(project, args, name == "edit_audio_clips", focus)
        }
        "edit_automation" => production::automation(project, args, focus),
        "edit_midi_expression" => expression::edit(project, args, focus),
        "write_pitch_glide" => expression::glide(project, args, focus),
        "load_sampler_instrument" => {
            timeline_audio::load_sampler(project, args, decoded_samples, focus)
        }
        "place_arrangement_clips" => clip_placement::place(project, args, focus),
        "choose_clip_take" => takes::choose(project, args, focus),
        "mix_snapshot" => production::mix(project, args),
        "apply_groove" => production::groove(project, args, focus),
        "edit_drum_hits" => production::drum(project, args, focus),
        "create_track" => action_create_track(project, args, discovered, focus),
        "set_track_mix" => action_set_track_mix(project, args, focus),
        "delete_track" => action_delete_track(project, args),
        "mount_plugin" => action_mount_plugin(project, args, discovered, focus),
        "place_audio_sample" => timeline_audio::place(project, args, decoded_samples, focus),
        "load_drum_rack_pad" => action_load_drum_rack_pad(project, args, decoded_samples, focus),
        "set_plugin_params" => action_set_plugin_params_in_project(project, args),
        "set_sidechain" => action_set_sidechain(project, args, discovered),
        "set_synth_patch" => action_set_synth_patch(project, args, focus),
        "set_tempo_meter_loop" => action_set_tempo_meter_loop(project, args),
        "upsert_drum_pattern" => action_upsert_drum_pattern(project, args, focus),
        "write_midi_notes" => action_write_midi_notes(project, args, focus, roles),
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
        .map(|t| summarize_track(project, t, &meter))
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
        // `bpm` and `time_signature` hold only at bar 1. Without these lists a
        // song with tempo or meter changes read as one constant tempo.
        "tempo_changes": project.tempo_points.iter().map(|p| json!({
            "tick": p.tick,
            "pos": meter.position(p.tick).to_string(),
            "bpm": p.bpm,
        })).collect::<Vec<_>>(),
        "time_signature_changes": project.signature_points.iter().map(|p| json!({
            "tick": p.tick,
            "pos": meter.position(p.tick).to_string(),
            "time_signature": format!("{}/{}", p.signature.numerator, p.signature.denominator),
        })).collect::<Vec<_>>(),
        "loop_region": {
            "enabled": project.transport.loop_region.enabled,
            "start_tick": project.transport.loop_region.start_tick,
            "end_tick": project.transport.loop_region.end_tick,
            "start_pos": meter.position(project.transport.loop_region.start_tick).to_string(),
            "end_pos": meter.position(project.transport.loop_region.end_tick).to_string(),
        },
        "master": {
            "volume": project.master_volume,
            "volume_automation_active":project.master_volume_automation.is_active(),
            "mono": project.master_mono,
            "effects": project.master_effects.iter().enumerate().map(|(idx, cfg)| json!({
                "effect_index": idx,
                "sidechain_track_id":cfg.sidechain_track_id,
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
    if let Some(err) = &runtime.last_stream_error {
        warnings.push(format!(
            "Audio stream reported {} errors. Latest error: {err}",
            runtime.stream_errors
        ));
    }
    if runtime.audio_configured && !runtime.audio_online {
        warnings.push(format!(
            "Audio output is configured but the stream is {}.",
            runtime.stream_state.unwrap_or("unavailable")
        ));
    } else if !runtime.audio_online {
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

fn output_destination(track: &Track) -> String {
    if track.is_vca() {
        return "No audio (VCA)".into();
    }
    if let Some(bus) = track.output_bus {
        return format!("track #{bus}");
    }
    if let Some(pair) = track.hardware_output {
        let left = u16::from(pair) * 2 + 1;
        return format!("Hardware outputs {left}/{}", left + 1);
    }
    "Master".into()
}

/// The other clips that share this clip's notes, for a client that is about to
/// edit several of them.
fn add_linked_with(clip: u64, project: &Project, value: &mut Value) {
    let copies = project.linked_copies(clip);
    if !copies.is_empty() {
        value["linked_with"] = copies.iter().copied().filter(|&id| id != clip).collect();
    }
}

/// Adds what an edit did to other copies of a linked phrase to a tool result.
pub fn add_phrase_news(value: &mut Value, news: &daw_core::PhraseNews) {
    if !value.is_object() || (news.followed.is_empty() && news.unlinked.is_empty()) {
        return;
    }
    value["linked_phrases"] = json!({
        "also_changed": news.followed,
        "now_independent": news.unlinked.iter().map(|(id, ..)| id).collect::<Vec<_>>(),
        "message": news.message(),
    });
}

fn summarize_track(project: &Project, track: &Track, meter: &daw_core::SignatureMap) -> Value {
    let clips: Vec<Value> = track
        .clips
        .iter()
        .map(|c| {
            let mut clip = json!({
                "id": c.id,
                "name": c.name,
                "start_tick": c.start_tick,
                "length_ticks": c.length_ticks,
                "start_pos": meter.position(c.start_tick).to_string(),
                "end_pos": meter.position(c.start_tick.saturating_add(c.length_ticks)).to_string(),
                "note_count": c.notes.len(),
                "take_count":c.takes.len(),
                "has_pattern": c.pattern.is_some(),
                "looped": c.looped,
                "loop_length_ticks": c.loop_length_ticks,
                "muted": c.muted,
            });
            add_linked_with(c.id, project, &mut clip);
            clip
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
                "take_count":c.takes.len(),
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
        "phase_invert":track.phase_invert,
        "solo": track.solo,
        "frozen": track.is_frozen(),
        "output_bus": track.output_bus,
        "hardware_output": track.hardware_output, "output_destination":output_destination(track),
        "automation": { "volume": track.volume_automation.is_active(), "pan":track.pan_automation.is_active(),
            "send_returns":track.send_automation.iter().filter(|s| s.lane.is_active()).map(|s|s.return_id).collect::<Vec<_>>() },
        "sends": track.sends.iter().map(|s| json!({
            "return_id": s.return_id,
            "level": s.level,
            "pre_fader": s.pre_fader,
        })).collect::<Vec<_>>(),
        "instrument": track.clap_instrument.as_ref().map(|cfg| {
            let mut obj = json!({
                "plugin_id": cfg.plugin_id,
                "name": cfg.plugin_name,
                "bypassed": cfg.bypassed,
            });
            if let Some(sample) = crate::plugins::inspect_builtin_sample(&cfg.plugin_id, &cfg.state_blob) {
                obj["sample"] = sample;
            }
            obj
        }),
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

    let lane_filter = args.get("lane").map(resolve_drum_lane).transpose()?;
    let full = args.get("include_hits") == Some(&Value::Bool(true));
    let pattern_json = clip.pattern.as_ref().map(|pat| {
        let mut hits=json!({});
        let mut variations = serde_json::Map::new();
        for bank in 0..4_u8 {
            let mut lanes = serde_json::Map::new();
            for lane in 0..16_u8 {
                if lane_filter.is_some_and(|l|l!=lane){continue}
                let steps = pat.lane_steps(lane);
                if full{
                    let details=(0..steps).filter_map(|step|{
                        let h=pat.hit(bank,lane,step)?;
                        Some(json!({"step":step,"velocity":h.velocity,"chance":h.chance,"repeats":h.repeats,"accent":h.accent,"nudge":h.nudge}))
                    }).collect::<Vec<_>>();
                    if !details.is_empty(){hits[["A","B","C","D"][usize::from(bank)]][drum_lane_name(usize::from(lane))]=json!(details);}
                }
                let has_any = (0..steps).any(|step| pat.hit(bank, lane, step).is_some());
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
                if lane_filter.is_some_and(|l|l!=lane){continue}
                let moved: serde_json::Map<String, Value> = (0..pat.lane_steps(lane))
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
            "grid": lane_grids_json(pat),
            "timing": timing,
            "solo_variation": pat.solo,
            "chain": pat.chain,
            "seed": pat.seed,
            "swing": pat.swing,
            "in_sync": clip.pattern_in_sync(),
            "variations": variations,"hits":hits,
        })
    });

    let from = args
        .get("start")
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .unwrap_or(0);
    let end = if let Some(bars) = args.get("bars") {
        meter.shift_bars(
            from,
            bars.as_i64()
                .filter(|n| (1..=64).contains(n))
                .ok_or("bars must be 1..64")?,
        )
    } else {
        u64::MAX
    };
    let (offset, limit) = page_args(args, clip.notes.len().max(1), usize::MAX);
    let filtered = clip.notes.iter().filter(|n| {
        n.start_tick >= from
            && n.start_tick < end
            && lane_filter.is_none_or(|l| n.pitch == PITCHES[l as usize])
    });
    let total = filtered.clone().count();
    let notes: Vec<Value> = filtered
        .skip(offset)
        .take(if args.get("include_notes") == Some(&Value::Bool(false)) {
            0
        } else {
            limit
        })
        .map(|n| {
            json!({
                "id": n.id,
                "pitch": n.pitch,
                "note": format_pitch(n.pitch),
                "velocity": n.velocity,
                "start_tick": n.start_tick,
                "duration_ticks": n.duration_ticks,
                "channel": n.channel,
                "local_pos": meter.position(n.start_tick).to_string(),
                "local_bar_beat": format_bar_beat_sixteenth(n.start_tick, &meter),
            })
        })
        .collect();

    let mut result = json!({
        "track_id": track.id,
        "track_name": track.name,
        "clip_id": clip.id,
        "clip_name": clip.name,
        "start_tick": clip.start_tick,
        "length_ticks": clip.length_ticks,
        "looped": clip.looped,
        "loop_length_ticks": clip.loop_length_ticks,
        "muted": clip.muted,
        "pattern": pattern_json,"note_count":total,"next_offset":(offset.saturating_add(notes.len())<total&&!notes.is_empty()).then_some(offset.saturating_add(notes.len())),"takes":clip.takes.len(),"controllers":clip.control_events.len(),
        "notes": notes,
    });
    add_linked_with(clip.id, project, &mut result);
    Ok(result)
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
        "scan": status.label(),
    });
    if offset.saturating_add(limit) < total {
        out["next_offset"] = json!(offset.saturating_add(limit));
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
    if let Some(track) = host.project().track(track_id) {
        let cfg = match role {
            ClapPluginRole::Instrument => track.clap_instrument.as_ref(),
            ClapPluginRole::Effect(idx) => track.clap_effects.get(usize::from(idx)),
        };
        if let Some(cfg) = cfg
            && let Some(sample) =
                crate::plugins::inspect_builtin_sample(&cfg.plugin_id, &cfg.state_blob)
        {
            out["sample"] = sample;
        }
    }
    if offset.saturating_add(limit) < total {
        out["next_offset"] = json!(offset.saturating_add(limit));
    }
    Ok(out)
}

/// A validated parameter change shared by live edits and batch previews/commits.
pub struct PluginParamEdit {
    pub track_id: u64,
    pub role: ClapPluginRole,
    pub updates: Vec<(u32, f64)>,
    disabled_automation: Vec<u32>,
}

impl PluginParamEdit {
    fn resolve(
        project: &Project,
        track_id: u64,
        role: ClapPluginRole,
        current: &[ParamDto],
        args: &Map<String, Value>,
    ) -> Result<Self, String> {
        let params = args
            .get("params")
            .and_then(Value::as_object)
            .ok_or("set_plugin_params requires a `params` object mapping name or ID -> number")?;
        let disable = match args.get("disable_automation") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("`disable_automation` must be a boolean")?,
        };
        let updates = resolve_param_updates(current, params)?;
        let lanes = if track_id == MASTER_BUS_ID {
            &project.master_param_automation
        } else {
            &project
                .track(track_id)
                .ok_or("track not found")?
                .param_automation
        };
        let slot = automation_slot(role);
        let mut disabled_automation = Vec::new();
        for lane in lanes {
            if lane.slot == slot
                && lane.lane.is_active()
                && updates.iter().any(|&(id, _)| id == lane.param_id)
            {
                if !disable {
                    let target = if track_id == MASTER_BUS_ID {
                        "master".into()
                    } else {
                        format!("track {track_id}")
                    };
                    return Err(format!(
                        "{target} {} parameter {:?} (ID {}) has active automation that overrides manual values. Set `disable_automation` to true to disable the targeted lanes and keep their points.",
                        role_label(role),
                        lane.name,
                        lane.param_id
                    ));
                }
                disabled_automation.push(lane.param_id);
            }
        }
        Ok(Self {
            track_id,
            role,
            updates,
            disabled_automation,
        })
    }

    /// Write built-in state and switch off the disclosed lanes in the same edit.
    /// Third-party values are dispatched by the live host after commit.
    pub fn apply_to_project(&self, project: &mut Project) -> Result<EditSync, String> {
        let cfg = project_slot_mut(project, self.track_id, self.role)
            .ok_or("no plug-in mounted in that slot")?;
        let mut sync = EditSync::NONE;
        if find_builtin_info(&cfg.plugin_id).is_some() {
            let blob = update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &self.updates)
                .ok_or("failed to encode built-in plug-in parameters")?;
            cfg.state_blob = blob.into();
            sync |= EditSync::CLAP;
        }
        if !self.disabled_automation.is_empty() {
            let lanes = if self.track_id == MASTER_BUS_ID {
                &mut project.master_param_automation
            } else {
                &mut project
                    .track_mut(self.track_id)
                    .ok_or("track not found")?
                    .param_automation
            };
            let slot = automation_slot(self.role);
            for lane in lanes {
                if lane.slot == slot && self.disabled_automation.contains(&lane.param_id) {
                    lane.lane.enabled = false;
                }
            }
            sync |= EditSync::SEQUENCE;
        }
        Ok(sync)
    }

    fn report(&self) -> Value {
        json!({
            "track_id": self.track_id,
            "role": role_label(self.role),
            "updated": self.updates.iter().map(|(id, val)| json!({ "id": id, "value": val })).collect::<Vec<_>>(),
            "disabled_automation": self.disabled_automation,
        })
    }
}

fn automation_slot(role: ClapPluginRole) -> u8 {
    match role {
        ClapPluginRole::Instrument => 0,
        ClapPluginRole::Effect(idx) => idx.saturating_add(1),
    }
}

fn set_plugin_params(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let (track_id, role) = resolve_target_slot(host.project(), args)?;
    let current = host.list_slot_params(track_id, role)?;
    let edit = PluginParamEdit::resolve(host.project(), track_id, role, &current, args)?;
    host.set_live_params(&edit)?;
    // Only the parameters this call changed: echoing a whole synth's table
    // back after every knob move would cost an agent hundreds of KiB.
    let after = host.list_slot_params(track_id, role)?;
    let params: Vec<_> = after
        .iter()
        .filter(|p| edit.updates.iter().any(|(id, _)| *id == p.id))
        .collect();
    let pending = edit.updates.iter().any(|(id, v)| {
        !params
            .iter()
            .any(|p| p.id == *id && (p.value - v).abs() <= 1e-6)
    });
    let mut report = edit.report();
    report["params"] = json!(params);
    report["readback_pending"] = json!(pending);
    Ok(report)
}

fn handle_transport(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    if [
        args.contains_key("action") || args.contains_key("position"),
        args.contains_key("loop_enabled"),
        args.contains_key("metronome_enabled") || args.contains_key("metronome_gain"),
    ]
    .into_iter()
    .filter(|b| *b)
    .count()
        > 1
    {
        return Err("Send transport, loop and metronome commands separately".into());
    }
    if let Some(action) = args.get("action").and_then(Value::as_str) {
        let normalized = action.trim().to_ascii_lowercase();
        let cmd = match normalized.as_str() {
            "play" => {
                if let Some(pos) = args.get("position") {
                    let tick = parse_position(pos, &host.project().signature_map())?;
                    host.run_transport(TransportCommand::SeekTick(tick))?;
                }
                TransportCommand::Play
            }
            "stop" | "pause" | "toggle" | "toggle_play" => {
                if args.get("position").is_some() {
                    return Err(format!(
                        "transport action {normalized:?} cannot be combined with `position`; use \"play\" or \"seek\""
                    ));
                }
                match normalized.as_str() {
                    "stop" => TransportCommand::Stop,
                    "pause" => TransportCommand::Pause,
                    _ => TransportCommand::TogglePlay,
                }
            }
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
    if !args.contains_key("plugin") && (args.contains_key("preset") || args.contains_key("params"))
    {
        return Err("create_track requires `plugin` when `preset` or `params` is supplied; use `synth_patch` for the built-in fallback synth".into());
    }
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
        project.track_mut(track_id).unwrap().folder = folder
            .trim()
            .chars()
            .take(daw_core::MAX_FOLDER_CHARS)
            .collect();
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
    let mut result = summarize_track(project, t, &project.signature_map());
    result["track_id"] = json!(track_id);
    Ok(result)
}

fn action_set_track_mix(
    project: &mut Project,
    args: &Map<String, Value>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    for (key, value) in args {
        let valid = match key.as_str() {
            "track" | "track_id" | "output_bus" => true,
            "name" | "folder" => value.is_string(),
            "muted" | "solo" | "mono" | "clear_sends" | "disable_automation" => value.is_boolean(),
            "volume" | "pan" | "stereo_width" | "input_trim_db" => value.is_number(),
            "sends" => value.is_array(),
            _ => return Err(format!("Unknown mix setting {key}")),
        };
        if !valid {
            return Err(format!("Invalid value for mix setting {key}"));
        }
    }
    let disable_automation = args
        .get("disable_automation")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    fn guard_lane(
        lane: &mut daw_core::AutomationLane,
        name: &str,
        disable: bool,
    ) -> Result<(), String> {
        if lane.is_active() {
            if !disable {
                return Err(format!(
                    "{name} has active automation; no edit applied. To disable that lane while preserving its points, set disable_automation:true."
                ));
            }
            lane.enabled = false;
        }
        Ok(())
    }
    let is_master = args
        .get("track")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("master"))
        || args.get("track_id").and_then(Value::as_u64) == Some(MASTER_BUS_ID);
    if args.contains_key("track") && args.contains_key("track_id") {
        return Err("Use only one track selector".into());
    }
    let track_id = if is_master {
        if let Some(key) = args.keys().find(|k| {
            !matches!(
                k.as_str(),
                "track" | "track_id" | "volume" | "mono" | "disable_automation"
            )
        }) {
            return Err(format!(
                "Master does not support {key}. Use volume or mono."
            ));
        }
        if let Some(vol) = args.get("volume").and_then(Value::as_f64) {
            guard_lane(
                &mut project.master_volume_automation,
                "master volume",
                disable_automation,
            )?;
            project.master_volume = (vol as f32).clamp(0.0, 1.5);
        }
        if let Some(mono) = args.get("mono").and_then(Value::as_bool) {
            project.master_mono = mono;
        }
        return Ok(json!({
            "track_id": "master",
            "volume": project.master_volume,
            "volume_automation_active":project.master_volume_automation.is_active(),
            "mono": project.master_mono,
        }));
    } else {
        resolve_track_id(project, args, "track")?
    };

    // These controls are baked into the freeze print, unlike mute, solo and
    // routing. Do not park invisible edits that only sound after unfreezing.
    if project.track(track_id).is_some_and(|t| t.is_frozen())
        && ["volume", "pan", "input_trim_db", "stereo_width"]
            .iter()
            .any(|key| args.contains_key(*key))
    {
        return Err("Unfreeze this track before changing volume, pan, input trim or stereo width; these controls are baked into its rendered audio.".into());
    }
    if args.contains_key("mono")
        || (args.contains_key("solo") && project.track(track_id).unwrap().is_return())
    {
        return Err("mono is master-only and return tracks do not support solo".into());
    }
    if let Some(new_name) = args.get("name").and_then(Value::as_str) {
        project.rename_track(track_id, new_name);
    }
    if let Some(bus_val) = args.get("output_bus") {
        let bus_id = if bus_val.is_null() {
            None
        } else {
            Some(resolve_track_id_value(project, bus_val)?)
        };
        if let Some(bus_id) = bus_id
            && project.track(track_id).and_then(|t| t.output_bus) != Some(bus_id)
        {
            mixing::check_audio_route(project, bus_id, track_id)?;
        }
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
        for send in &mut track.send_automation {
            guard_lane(
                &mut send.lane,
                &format!("send to return {}", send.return_id),
                disable_automation,
            )?;
        }
        track.sends.clear();
    }
    if let Some(sends) = args.get("sends").and_then(Value::as_array) {
        // A controller may send both the displayed name and its cached ID.
        // Never route audio when those identify different returns.
        let mut requested = HashMap::<u64, (f32, Option<bool>)>::new();
        for send in sends {
            let obj = send
                .as_object()
                .ok_or_else(|| "each send entry must be {return, level, pre_fader?}".to_owned())?;
            let return_id = match (obj.get("return"), obj.get("return_id")) {
                (Some(target), Some(alias)) => {
                    let id = resolve_track_id_value(project, target)?;
                    if resolve_track_id_value(project, alias)? != id {
                        return Err("send selectors return and return_id identify different tracks; use one destination".into());
                    }
                    id
                }
                (Some(target), None) | (None, Some(target)) => {
                    resolve_track_id_value(project, target)?
                }
                (None, None) => return Err("send entry requires `return` (id or name)".into()),
            };
            let level = obj
                .get("level")
                .and_then(Value::as_f64)
                .ok_or_else(|| "send entry requires numeric `level` (0.0..=1.0)".to_owned())?;
            let pre = obj
                .get("pre_fader")
                .map(|v| v.as_bool().ok_or("pre_fader must be a boolean"))
                .transpose()?;
            let level = level as f32;
            let (earlier_level, earlier_tap) = requested.entry(return_id).or_insert((level, pre));
            if *earlier_level != level || earlier_tap.zip(pre).is_some_and(|(a, b)| a != b) {
                return Err(format!(
                    "conflicting send settings for return {return_id}; specify one level and tap per destination"
                ));
            }
            // An omitted tap preserves the current setting, including an
            // explicit tap in a previous equivalent entry.
            *earlier_tap = earlier_tap.or(pre);
            if let Some(send) = project.track_mut(track_id).and_then(|t| {
                t.send_automation
                    .iter_mut()
                    .find(|s| s.return_id == return_id)
            }) {
                guard_lane(
                    &mut send.lane,
                    &format!("send to return {return_id}"),
                    disable_automation,
                )?;
            }
            if level > 0.0 {
                mixing::check_audio_route(project, return_id, track_id)?;
            }
            if !project.set_send_level_and_tap(track_id, return_id, level, pre) {
                return Err(format!(
                    "could not set send from track {track_id} to return {return_id}"
                ));
            }
        }
    }
    let track = project
        .track_mut(track_id)
        .ok_or_else(|| format!("track {track_id} not found"))?;
    if let Some(vol) = args.get("volume").and_then(Value::as_f64) {
        guard_lane(
            &mut track.volume_automation,
            "track volume",
            disable_automation,
        )?;
        track.volume = (vol as f32).clamp(0.0, 1.5);
    }
    if let Some(pan) = args.get("pan").and_then(Value::as_f64) {
        guard_lane(&mut track.pan_automation, "track pan", disable_automation)?;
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
        track.folder = folder
            .trim()
            .chars()
            .take(daw_core::MAX_FOLDER_CHARS)
            .collect();
    }
    *focus = Some((track_id, None));
    let t = project.track(track_id).unwrap();
    let mut result = summarize_track(project, t, &project.signature_map());
    result["track_id"] = json!(track_id);
    Ok(result)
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

    let requested = match args.get("slot") {
        None if is_master => Some(false),
        None => None,
        Some(v) => match v
            .as_str()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("instrument" | "inst") => Some(true),
            Some("effect" | "fx") => Some(false),
            _ => return Err("slot must be instrument or effect".into()),
        },
    };
    let plugin_query = args
        .get("plugin")
        .and_then(Value::as_str)
        .ok_or("mount_plugin requires a plugin ID, alias or scanned name")?;
    let (mut cfg, prefer_inst) =
        crate::plugins::resolve_plugin_mount(plugin_query, discovered, requested)?;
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
        if sc_id == track_id {
            return Err("sidechain_source cannot be the same track".into());
        }
        if sidechain_capable(&cfg.plugin_id, discovered) == Some(false) {
            return Err(format!("{} has no sidechain input", cfg.plugin_name));
        }
        mixing::check_route(project, track_id, sc_id)?;
        cfg.sidechain_track_id = Some(sc_id);
    }

    let effect_index_arg = args
        .get("effect_index")
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("effect_index must be a nonnegative integer")
        })
        .transpose()?;
    if let Some(index) = effect_index_arg {
        let count = if is_master {
            project.master_effects.len()
        } else {
            project
                .track(track_id)
                .ok_or("track not found")?
                .clap_effects
                .len()
        };
        if prefer_inst || index >= count {
            return Err(format!(
                "no existing effect slot {index} to replace; omit effect_index to append an effect"
            ));
        }
    }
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
    let cfg = project_slot_mut(project, track_id, role)
        .ok_or_else(|| "no plug-in mounted in that slot".to_owned())?;
    let current = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob)
        .ok_or_else(|| "batch parameter edits currently only support built-in plug-ins; call set_plugin_params directly for third-party plug-ins".to_owned())?;
    let edit = PluginParamEdit::resolve(project, track_id, role, &current, args)?;
    edit.apply_to_project(project)?;
    Ok(edit.report())
}

/// Whether an insert can take a sidechain input: `Some` when known (the
/// built-in Compressor, or a scanned plug-in's declared ports), `None` for a
/// plug-in that was never scanned in this session.
fn sidechain_capable(plugin_id: &str, discovered: &[DiscoveredClapPlugin]) -> Option<bool> {
    if let Some(info) = crate::plugins::find_builtin_info(plugin_id) {
        return Some(info.has_sidechain);
    }
    discovered
        .iter()
        .find(|d| d.id == plugin_id)
        .map(|d| d.has_sidechain)
}

fn action_set_sidechain(
    project: &mut Project,
    args: &Map<String, Value>,
    discovered: &[DiscoveredClapPlugin],
) -> Result<Value, String> {
    if args.contains_key("source_track") == args.contains_key("source_track_id") {
        return Err("Specify one sidechain source or explicit null to disconnect".into());
    }
    let track_id = if args
        .get("track")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("master"))
    {
        MASTER_BUS_ID
    } else {
        resolve_track_id(project, args, "track")?
    };
    let source_id = match args
        .get("source_track")
        .or_else(|| args.get("source_track_id"))
    {
        Some(v) if !v.is_null() => {
            let sid = resolve_track_id_value(project, v)?;
            if sid == track_id {
                return Err("sidechain source_track cannot be the same track".to_owned());
            }
            mixing::check_route(project, track_id, sid)?;
            Some(sid)
        }
        _ => None,
    };
    let effects = if track_id == MASTER_BUS_ID {
        &mut project.master_effects
    } else {
        &mut project
            .track_mut(track_id)
            .ok_or("Unknown sidechain target")?
            .clap_effects
    };
    let effect_index = match args.get("effect_index").and_then(Value::as_u64) {
        Some(index) => index as usize,
        // Without an index, pick the one insert this can apply to rather than
        // silently wiring slot 0, which may be an EQ that ignores the input.
        None => {
            let candidates: Vec<usize> = effects
                .iter()
                .enumerate()
                .filter(|(_, cfg)| match source_id {
                    Some(_) => sidechain_capable(&cfg.plugin_id, discovered) != Some(false),
                    None => cfg.sidechain_track_id.is_some(),
                })
                .map(|(i, _)| i)
                .collect();
            match candidates.as_slice() {
                [only] => *only,
                [] if source_id.is_none() => {
                    return Err("no insert on this track has a sidechain to disconnect".into());
                }
                [] => {
                    return Err(
                        "no insert on this track accepts a sidechain; mount a Compressor first"
                            .into(),
                    );
                }
                several => {
                    return Err(format!(
                        "several inserts could take this sidechain (effect_index {several:?}); pass effect_index"
                    ));
                }
            }
        }
    };
    let cfg = effects
        .get_mut(effect_index)
        .ok_or_else(|| format!("no insert effect at index {effect_index}"))?;
    if source_id.is_some() && sidechain_capable(&cfg.plugin_id, discovered) == Some(false) {
        return Err(format!(
            "{} at effect_index {effect_index} has no sidechain input",
            cfg.plugin_name
        ));
    }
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
        project.set_tempo_map(bpm, project.tempo_points.clone())?;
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
    if let Some(count) = args.get("loop_bars") {
        let bars = count
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("loop_bars must be a positive whole number")?;
        if args.contains_key("loop_start") || args.contains_key("loop_end") {
            return Err("choose loop_bars or explicit loop endpoints, not both".into());
        }
        region.start_tick = 0;
        region.end_tick = meter.bar_tick(bars);
        region.enabled = args
            .get("loop_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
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

    let track = project.track(track_id).unwrap();
    let (clip_id, existed) = if args.contains_key("clip_id") || args.contains_key("clip") {
        (resolve_clip_id(track, args)?, true)
    } else if track
        .clips
        .iter()
        .filter(|c| c.pattern.is_some() && c.start_tick == start_tick)
        .count()
        > 1
    {
        return Err("Multiple patterns at this position. Specify clip_id.".into());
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
    // A short or non-integer-cycle loop is an arrangement decision, not an
    // incomplete pattern. Editing a hit must not expand its cropped length.
    let cycle = clip.loop_cycle_ticks();
    let keep_cropped_span =
        existed && clip.looped && (clip.length_ticks < cycle || clip.length_ticks % cycle != 0);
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
        let meter = project.signature_map();
        let first = meter.bar_index(start_tick);
        if bars > 4
            || (0..bars).any(|i| {
                meter
                    .bar_tick(first + i + 1)
                    .saturating_sub(meter.bar_tick(first + i))
                    != 3840
            })
        {
            return Err("Use explicit step length instead of bars outside full 4/4 bars".into());
        }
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
    if let Some(swing_val) = args.get("swing").filter(|v| !v.is_null()) {
        // Whole numbers 0..=75, also when a client sends them as 16.0.
        let amount = |v: &Value, what: &str| {
            v.as_f64()
                .filter(|s| s.fract() == 0. && (0. ..=75.).contains(s))
                .map(|s| s as u8)
                .ok_or_else(|| format!("{what} must be a whole number 0..=75"))
        };
        if let Some(obj) = swing_val.as_object() {
            for (lane_key, sval) in obj {
                let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
                pattern.swing[usize::from(lane)] =
                    amount(sval, &format!("swing for {lane_key:?}"))?;
            }
        } else {
            pattern.swing = [amount(swing_val, "swing")?; 16];
        }
    }

    let mut regridded = 0;
    if let Some(grids) = args.get("grid") {
        let grids = grids.as_object().ok_or(
            "`grid` must map drum lane -> \"1/16\", \"1/16t\", \"1/32\" or \"1/8t\", e.g. {\"closed_hat\": \"1/16t\"}",
        )?;
        for (lane_key, value) in grids {
            let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
            let grid = value
                .as_str()
                .and_then(daw_core::steps::StepGrid::parse)
                .ok_or_else(|| {
                    format!(
                        "grid for {lane_key:?} must be \"1/16\", \"1/16t\", \"1/32\" or \"1/8t\""
                    )
                })?;
            regridded += pattern.set_grid(lane, grid);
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
    } else if !keep_cropped_span
        && (changed || modified)
        && let Some(clip) = project.clip(track_id, clip_id)
        && clip.looped
        && clip.length_ticks < duration
    {
        project.resize_clip(track_id, clip_id, duration);
    }

    *focus = Some((track_id, Some(clip_id)));
    let clip = project.clip(track_id, clip_id).unwrap();
    let mut result = json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "clip_name": clip.name,
        "duration_ticks": duration,
        "note_count": clip.notes.len(),
        "looped": clip.looped,
        "length_ticks": clip.length_ticks,
    });
    if let Some(p) = clip.pattern.as_deref() {
        let grids = lane_grids_json(p);
        if !grids.is_empty() {
            result["grid"] = Value::Object(grids);
        }
    }
    if regridded > 0 {
        result["regrid_dropped_hits"] = json!(regridded);
    }
    Ok(result)
}

/// Lanes not on the default 1/16 grid, with their step size and count.
fn lane_grids_json(p: &Pattern) -> Map<String, Value> {
    (0..16u8)
        .filter(|&lane| p.grid(lane) != daw_core::steps::StepGrid::Sixteenth)
        .map(|lane| {
            let g = p.grid(lane);
            (
                drum_lane_name(usize::from(lane)).to_owned(),
                json!({"grid":g.label(),"steps":p.lane_steps(lane),"ticks_per_step":g.ticks(),"max_nudge_ticks":g.max_nudge()}),
            )
        })
        .collect()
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
    // Every lane's whole key space, hidden steps included.
    if clear_existing {
        for lane in 0..16_u8 {
            for step in 0..128_u8 {
                pattern.set(bank, lane, step, None);
            }
        }
    }
    for (lane_key, val) in lanes_obj {
        let lane = resolve_drum_lane(&Value::String(lane_key.clone()))?;
        let lane_steps = pattern.lane_steps(lane);
        if !clear_existing {
            for step in 0..128_u8 {
                pattern.set(bank, lane, step, None);
            }
        }
        if let Some(grid) = val.as_str() {
            for (step, hit) in parse_step_grid(grid, lane_steps, default_vel).map_err(|e| {
                format!(
                    "{lane_key}: {e} ({} grid: {} steps per bar)",
                    pattern.grid(lane).label(),
                    pattern.grid(lane).per_page()
                )
            })? {
                let nudge = kept_nudge(lane, step);
                // ASCII cannot encode probability or exact dynamics. Keep surviving
                // hits when their glyph is unchanged, including accented ratchets.
                let old = prior.hit(bank, lane, step);
                let hit = if let Some(prev) = old
                    && !clear_existing
                {
                    if crate::music::hit_glyph(prev) == crate::music::hit_glyph(hit) {
                        prev
                    } else {
                        Hit {
                            chance: prev.chance,
                            ..hit
                        }
                    }
                } else {
                    hit
                };
                pattern.set(bank, lane, step, Some(Hit { nudge, ..hit }));
            }
        } else if let Some(steps) = val.as_array() {
            for item in steps {
                if let Some(step_idx) = item.as_u64() {
                    let s = u8::try_from(step_idx)
                        .ok()
                        .filter(|&x| x < lane_steps)
                        .ok_or_else(|| format!("step {step_idx} out of range 0..{lane_steps}"))?;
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
                        .filter(|&x| x < lane_steps)
                        .ok_or_else(|| format!("step {s_num} out of range 0..{lane_steps}"))?;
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
                        Some(value) => parse_nudge(pattern, lane, value, s)?,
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
/// half a step of the lane's grid either way, and never before the pattern starts.
pub(crate) fn parse_nudge(
    pattern: &Pattern,
    lane: u8,
    value: &Value,
    step: u8,
) -> Result<i16, String> {
    let range = pattern.lane_nudge_range(lane, step);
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
            let lane_steps = pattern.lane_steps(lane);
            let step = step_key
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|&step| step < lane_steps)
                .ok_or_else(|| format!("timing step {step_key:?} out of range 0..{lane_steps}"))?;
            let nudge = parse_nudge(pattern, lane, ticks, step)?;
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
    roles: &mut preview::Roles,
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

    let track = project.track(track_id).unwrap();
    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("append")
        .trim()
        .to_ascii_lowercase();
    if args.contains_key("clip_name") && clip_name.is_none() {
        return Err("clip_name must be nonempty".into());
    }
    let existing = if args.contains_key("clip_id") || args.contains_key("clip") {
        Some(resolve_clip_id(track, args)?)
    } else if let Some(name) = clip_name {
        let mut matching = track
            .clips
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case(name));
        let found = matching.next().map(|c| c.id);
        if matching.next().is_some() {
            return Err("Multiple clips have this name. Use clip_id.".into());
        }
        found
    } else if !args.contains_key("clip_start")
        && (mode == "clear" || track.clips.iter().any(|c| c.pattern.is_none()))
    {
        Some(resolve_clip_id(track, args)?)
    } else {
        None
    };
    let clip_id = if let Some(id) = existing {
        let c = project.clip(track_id, id).unwrap();
        if clip_name.is_some_and(|name| !c.name.eq_ignore_ascii_case(name))
            || args.contains_key("clip_start") && c.start_tick != clip_start
        {
            return Err("clip_name or clip_start conflicts with the selected clip".into());
        }
        id
    } else if mode == "clear" {
        return Err("Clear requires an existing clip".into());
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

    match mode.as_str() {
        "append" => {}
        "replace" | "clear" => {
            let c = project.clip(track_id, clip_id).unwrap();
            if (!c.control_events.is_empty()
                || !c.takes.is_empty()
                || !c.trimmed_control_events.is_empty()
                || !c.trimmed_notes.is_empty()
                || !c.trimmed_takes.is_empty())
                && args.get("discard_clip_data") != Some(&Value::Bool(true))
            {
                return Err("This clip contains controllers, takes or trimmed material. Use edit_midi_notes or explicitly set discard_clip_data:true to erase them.".into());
            }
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
        if !auto_extend && start_tick >= clip_editable_len {
            return Err(format!(
                "note #{idx} starts outside this fixed-length clip ({clip_editable_len} ticks); enable auto_extend or move its start inside the clip"
            ));
        }
        let note_end = start_tick.saturating_add(duration_ticks);
        max_end = max_end.max(note_end);

        let role = obj
            .get("role")
            .map(|v| {
                serde_json::from_value::<MidiVoice>(v.clone())
                    .map_err(|_| format!("note #{idx} role must be melody, bass or chords"))
            })
            .transpose()?;
        let channel = obj
            .get("channel")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_u64()
                    .filter(|n| *n < 16)
                    .map(|n| n as u8)
                    .ok_or_else(|| format!("note #{idx} channel must be 0..15 or null"))
            })
            .transpose()?;
        for pitch in pitches {
            if let Some(nid) = project.add_note_with_channel(
                track_id,
                clip_id,
                pitch,
                velocity,
                start_tick,
                duration_ticks,
                channel,
            ) {
                if let Some(role) = role {
                    roles.written(track_id, clip_id, nid, role);
                }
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
    let note_ids = note_selection(track, clip_id, args)?;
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
            // `as u8` used to wrap 300 to 44; the schema caps it at 127 too.
            let vel = args
                .get("velocity_range")
                .and_then(Value::as_u64)
                .map_or(10, |v| u8::try_from(v.min(127)).unwrap_or(127));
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

    let note_ids = note_selection(track, clip_id, args)?;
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

    let (mut matched, is_looped, loop_len) = {
        let notes: Vec<_> = clip
            .notes
            .iter()
            .filter(|n| note_ids.is_empty() || note_ids.binary_search(&n.id).is_ok())
            .filter(|n| filter_pitch.is_none_or(|p| n.pitch == p))
            .filter(|n| match (start_from, start_to) {
                (Some(from), Some(to)) if from == to => n.start_tick == from,
                (Some(from), Some(to)) => n.start_tick >= from && n.start_tick < to,
                (Some(from), None) => n.start_tick >= from,
                (None, Some(to)) => n.start_tick < to,
                (None, None) => true,
            })
            .copied()
            .collect();
        (
            notes,
            clip.looped,
            clip.loop_cycle_ticks().min(clip.length_ticks.max(1)),
        )
    };

    if args.get("delete").and_then(Value::as_bool).unwrap_or(false) {
        let ids: Vec<_> = matched.iter().map(|n| n.id).collect();
        let deleted = project.delete_notes(track_id, clip_id, &ids);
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
    let tick_alias = |alias: &str, musical: &str, minimum: u64| -> Result<Option<u64>, String> {
        let Some(v) = args.get(alias) else {
            return Ok(None);
        };
        if args.contains_key(musical) {
            return Err(format!("Use {alias} or {musical}, not both"));
        }
        v.as_u64()
            .filter(|n| *n >= minimum)
            .map(Some)
            .ok_or_else(|| format!("{alias} must be an integer >= {minimum} (PPQ ticks)"))
    };
    let start_ticks = tick_alias("start_tick", "start", 0)?;
    let duration_ticks = tick_alias("duration_ticks", "duration", 1)?;
    let new_start = args
        .get("start")
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .or(start_ticks);
    let start_delta_ticks = args.get("start_delta_ticks").and_then(Value::as_i64);
    let new_duration = args.get("duration");

    if new_pitch.is_none()
        && new_velocity.is_none()
        && new_start.is_none()
        && start_delta_ticks.is_none()
        && duration_ticks.is_none()
        && new_duration.is_none()
    {
        return Err(
            "edit_midi_notes requires `delete: true` or at least one update field (`pitch`, `velocity`, `start`, `start_delta_ticks`, `duration`)"
                .to_owned(),
        );
    }

    // Validate and compute every destination from the same original performance.
    // Applying each note separately briefly overlays adjacent gates and can strand
    // pressure accents (or attach them to a neighbor) in a group nudge.
    for note in &mut matched {
        let base_start = new_start.unwrap_or(note.start_tick);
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
        note.start_tick = target_start;
        note.pitch = new_pitch.unwrap_or(note.pitch);
        note.velocity = new_velocity.unwrap_or(note.velocity);
        if let Some(dur) = new_duration
            .map(|value| parse_duration(value, &meter, target_start))
            .transpose()?
            .or(duration_ticks)
        {
            note.duration_ticks = dur;
        }
    }
    let updated = project.update_notes(track_id, clip_id, &matched);
    if updated > 0
        && let Some(clip) = project.clip_mut(track_id, clip_id)
    {
        clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
    }
    *focus = Some((track_id, Some(clip_id)));
    Ok(json!({
        "track_id": track_id,
        "clip_id": clip_id,
        "matched_count": matched.len(),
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
    // Bar and beat quantization must select real meter boundaries, even
    // when a general-purpose agent supplies a swing preference. Triplets
    // already have their own subdivisions. Keep the requested swing in the
    // result, while explicitly reporting when it was not applied.
    let effective_swing = if matches!(grid, Grid::Musical(d) if matches!(d, GridDivision::Bar | GridDivision::Beat) || d.is_triplet())
    {
        0.0
    } else {
        swing
    };
    let note_ids = note_selection(track, clip_id, args)?;

    let meter = project.signature_map();
    let (clip_start, mut notes_snapshot) = {
        let clip = project
            .clip(track_id, clip_id)
            .ok_or_else(|| format!("clip {clip_id} not found on track {track_id}"))?;
        let snap: Vec<(u64, u64)> = clip
            .notes
            .iter()
            .filter(|n| note_ids.is_empty() || note_ids.binary_search(&n.id).is_ok())
            .map(|n| (n.id, n.start_tick))
            .collect();
        (clip.start_tick, snap)
    };

    for (_, old_start) in &mut notes_snapshot {
        let abs_tick = clip_start.saturating_add(*old_start);
        let snapped_abs = match grid {
            Grid::Fixed(step, _) => snap_tick_with_swing(abs_tick, step, effective_swing),
            Grid::Musical(division) => {
                if effective_swing > 0.0 {
                    // Like the piano roll, restart the swing pairs at the
                    // actual bar start. An odd-meter bar or imported partial
                    // bar must not flip the next bar's downbeat into an offbeat.
                    let bar = meter.bar_index(abs_tick);
                    let base = meter.bar_tick(bar);
                    let step = division.ticks(meter.at(abs_tick));
                    base.saturating_add(snap_tick_with_swing(
                        abs_tick - base,
                        step,
                        effective_swing,
                    ))
                    .min(meter.bar_tick(bar.saturating_add(1)))
                } else {
                    meter.snap(abs_tick, division)
                }
            }
        };
        let target_local = snapped_abs.saturating_sub(clip_start);
        let blended = ((*old_start as f64) + ((target_local as f64 - *old_start as f64) * strength))
            .round()
            .max(0.0) as u64;
        *old_start = blended;
    }
    let moved = project.quantize_notes_to(track_id, clip_id, &notes_snapshot);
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
        "effective_swing": effective_swing,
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
    if args
        .get("choke_group")
        .and_then(Value::as_u64)
        .is_some_and(|v| v > 4)
    {
        return Err("choke_group must be 0..4".into());
    }
    let start = args
        .get("start_frac")
        .and_then(Value::as_f64)
        .map_or(meta.start_frac, |v| v as f32);
    let end = args
        .get("end_frac")
        .and_then(Value::as_f64)
        .map_or(meta.end_frac, |v| v as f32);
    if start >= end {
        return Err("Pad start_frac must be below end_frac".into());
    }
    let tune_to = args.get("tune_to").map(|v| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("tune_to must be a note name such as \"F\" or \"F1\"")
    });
    let tune_to = tune_to.transpose()?;
    if tune_to.is_some() && args.contains_key("pitch_semitones") {
        return Err("Use either tune_to or pitch_semitones, not both".into());
    }
    let mut tuning = Value::Null;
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
        let mut counts = pad_sample_frames(&cfg.state_blob);
        for (index, reference) in daw_engine::sample_refs::unmeasured_pad_refs(&cfg.state_blob) {
            if index != pad {
                let audio=decoded_samples.get(&reference.path).ok_or("Cannot verify the existing drum rack sample budget. Reload the referenced pad.")?;
                counts[index] = audio
                    .frame_count()
                    .saturating_sub(reference.start_frame as usize)
                    .min(MAX_PAD_FRAMES);
            }
        }
        let other_frames: usize = counts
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
        if let Some(target) = tune_to {
            let (start, end) = meta.playback_frame_range(frames);
            let detected = sample_describe::detect_audio_pitch(decoded, start, end).ok_or_else(|| {
                format!("No clear pitch found in the selected pad range of {path_str:?}; set pitch_semitones by ear instead")
            })?;
            let shift = sample_describe::tuning_shift(detected, target)?;
            if !(-24.0..=24.0).contains(&shift) {
                return Err(format!(
                    "Tuning to {target} needs {shift:.1} semitones, outside -24..24"
                ));
            }
            meta.pitch_semitones = ((shift * 100.0).round() / 100.0) as f32;
            tuning = json!({"detected":format_pitch(detected.round().clamp(0.0, 127.0) as u8),
                "detected_cents":((detected - detected.round()) * 100.0).round(),"target":target,"semitones":meta.pitch_semitones,"source_frame_range":[start,end]});
        }
        cfg.state_blob = set_pad_sample_ref(
            &cfg.state_blob,
            pad,
            &meta,
            SampleRef {
                frames: frames as u32,
                ..SampleRef::whole(path_str)
            },
        )
        .into();
    } else {
        if tune_to.is_some() {
            return Err("tune_to needs sample_path so the sample's pitch can be measured".into());
        }
        apply_pad_meta_overrides(&mut meta, args);
        cfg.state_blob = update_pad_meta(&cfg.state_blob, pad, &meta).into();
    }

    let ref_path = pad_sample_ref(&cfg.state_blob, pad).map(|r| r.path);
    *focus = Some((track_id, None));
    let mut result = json!({
        "track_id": track_id,
        "pad": pad,
        "midi_note": RACK_BASE_KEY + pad as u8,
        "name": meta.name,
        "sample_path": ref_path,
        "sample_rate": meta.sample_rate,
        "frames": meta.frame_count,
        "rack_frame_limit":MAX_RACK_TOTAL_FRAMES,
        "gain_db": meta.gain_db,
        "decay_secs": meta.decay_secs,
        "pan": meta.pan,
        "pitch_semitones": meta.pitch_semitones,
        "one_shot": meta.one_shot,
        "reverse": meta.reverse,
        "choke_group": meta.choke_group,
    });
    if !tuning.is_null() {
        result["tuning"] = tuning;
    }
    Ok(result)
}

fn apply_pad_meta_overrides(meta: &mut DrumPadMeta, args: &Map<String, Value>) {
    if let Some(name) = args.get("name").and_then(Value::as_str) {
        meta.name = name.trim().to_owned();
    }
    if let Some(g) = args.get("gain_db").and_then(Value::as_f64) {
        meta.gain_db = (g as f32).clamp(DrumPadMeta::MIN_GAIN_DB, DrumPadMeta::MAX_GAIN_DB);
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
        meta.decay_secs = (d as f32).clamp(0.0, DrumPadMeta::MAX_DECAY_SECS);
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
        meta.choke_group = c as u8;
    }
}

fn resolve_track_id(
    project: &Project,
    args: &Map<String, Value>,
    key: &str,
) -> Result<u64, String> {
    if args.contains_key(key) && args.contains_key(&format!("{key}_id")) {
        return Err(format!("Provide only one of {key} or {key}_id"));
    }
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
        return Err(crate::protocol::recovery(
            "missing_target",
            format!("track ID {id} not found"),
            Some("track"),
        ));
    }
    if let Some(s) = value.as_str() {
        return resolve_track_id_str(project, s);
    }
    Err("track identifier must be a numeric track ID or track name".to_owned())
}

// Keep accepting legacy quoted IDs, but never let that convenience override a
// real label. Musicians frequently name clips "808", "909", or a take number.
fn numeric_text_selector<'a>(
    text: &str,
    candidates: impl Iterator<Item = (u64, &'a str)>,
    kind: &str,
) -> Result<Option<u64>, String> {
    let Ok(id) = text.parse::<u64>() else {
        return Ok(None);
    };
    let mut exists = false;
    let mut different_named = None;
    for (key, name) in candidates {
        if key == id {
            exists = true;
        } else if name == text {
            different_named = Some(key);
        }
    }
    if exists && let Some(named) = different_named {
        return Err(format!(
            "Ambiguous {kind} selector {text:?}: it is ID {id} but also the name of {kind} {named}. Pass the intended ID as a JSON number."
        ));
    }
    Ok(exists.then_some(id))
}

fn resolve_track_id_str(project: &Project, raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if let Some(id) = numeric_text_selector(
        trimmed,
        project.tracks.iter().map(|t| (t.id, t.name.as_str())),
        "track",
    )? {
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
    Err(crate::protocol::recovery(
        "missing_target",
        format!("track {trimmed:?} not found"),
        Some("track"),
    ))
}

fn resolve_clip_id(track: &Track, args: &Map<String, Value>) -> Result<u64, String> {
    if args.contains_key("clip_id") && args.contains_key("clip") {
        return Err("Use only one of clip or clip_id".into());
    }
    if args.get("clip_id").is_some_and(|v| !v.is_u64()) {
        return Err("clip_id must be a non-negative integer. Use clip for a name.".into());
    }
    let selector = args.get("clip_id").or_else(|| args.get("clip"));
    let id = match selector.and_then(Value::as_str) {
        Some(text) => numeric_text_selector(
            text.trim(),
            track.clips.iter().map(|c| (c.id, c.name.as_str())),
            "MIDI clip",
        )?,
        None => selector.and_then(Value::as_u64),
    };
    if let Some(id) = id {
        return track
            .clips
            .iter()
            .any(|c| c.id == id)
            .then_some(id)
            .ok_or_else(|| {
                crate::protocol::recovery(
                    "missing_target",
                    format!("MIDI clip {id} not found on track {:?}", track.name),
                    Some("clip_id"),
                )
            });
    }
    let name = selector
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .ok_or("clip must be an ID or name")
        })
        .transpose()?;
    let mut found = track
        .clips
        .iter()
        .filter(|c| name.is_none_or(|n| c.name.eq_ignore_ascii_case(n)));
    let c = found
        .next()
        .ok_or_else(|| format!("No matching MIDI clip on track {:?}", track.name))?;
    if found.next().is_some() {
        return Err(format!(
            "Ambiguous MIDI clip on {:?}. Use an ID. Candidates (id, start tick, end tick): {:?}",
            track.name,
            track
                .clips
                .iter()
                .filter(|c| name.is_none_or(|n| c.name.eq_ignore_ascii_case(n)))
                .take(12)
                .map(|c| (
                    c.id,
                    c.start_tick,
                    c.start_tick.saturating_add(c.length_ticks)
                ))
                .collect::<Vec<_>>()
        ));
    }
    Ok(c.id)
}

fn note_selection(
    track: &Track,
    clip_id: u64,
    args: &Map<String, Value>,
) -> Result<Vec<u64>, String> {
    let Some(value) = args.get("note_ids") else {
        return Ok(Vec::new());
    };
    let ids = value
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("note_ids must be a nonempty array. Omit it for a whole-clip transform.")?;
    let clip = track
        .clips
        .iter()
        .find(|c| c.id == clip_id)
        .ok_or("Missing clip")?;
    let valid: std::collections::HashSet<_> = clip.notes.iter().map(|n| n.id).collect();
    let mut selected = Vec::new();
    for (i, v) in ids.iter().enumerate() {
        selected.push(
            v.as_u64()
                .filter(|n| valid.contains(n))
                .ok_or_else(|| format!("note_ids[{i}] is not an ID in clip {clip_id}"))?,
        );
    }
    selected.sort_unstable();
    selected.dedup();
    Ok(selected)
}

fn resolve_target_slot(
    project: &Project,
    args: &Map<String, Value>,
) -> Result<(u64, ClapPluginRole), String> {
    if args.contains_key("track") && args.contains_key("track_id") {
        return Err("Use only one track selector".into());
    }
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
    if let Some(i) = args.get("effect_index").and_then(Value::as_u64)
        && (matches!(slot_str.as_str(), "instrument" | "inst")
            || slot_str
                .strip_prefix("effect:")
                .is_some_and(|v| v.trim().parse::<u64>().ok() != Some(i)))
    {
        return Err("Conflicting slot and effect_index".into());
    }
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
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or("Invalid effect_index")
            })
            .transpose()?
            .unwrap_or(0);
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
pub(crate) mod tests;
