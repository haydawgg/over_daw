//! Place library audio into the same project model the timeline imports into.
use super::*;

const SEARCH_HISTORY: usize = 512;

impl SessionMemory {
    /// Remember only the paths actually returned to this session (not the
    /// surrounding directories or the entire index). Never serialized.
    pub fn remember_sample_search(&mut self, result: &Value) {
        for item in result["samples"].as_array().into_iter().flatten() {
            if item["timeline_eligible"] == true
                && let Some(path) = item["path"].as_str()
                && Path::new(path).is_absolute()
                && Path::new(path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        ["wav", "flac", "ogg", "mp3"]
                            .iter()
                            .any(|e| e.eq_ignore_ascii_case(ext))
                    })
            {
                self.sample_paths.retain(|p| p != path);
                self.sample_paths.push_back(path.to_owned());
                if self.sample_paths.len() > SEARCH_HISTORY {
                    self.sample_paths.pop_front();
                }
            }
        }
    }

    /// Used before *any* desktop worker opens the file, including in batches.
    pub fn timeline_sample_path<'a>(
        &self,
        args: &'a Map<String, Value>,
    ) -> Result<&'a str, String> {
        let path = args
            .get("sample_path")
            .and_then(Value::as_str)
            .ok_or("sample_path required")?;
        self.sample_paths.iter().any(|p| p == path).then_some(path)
            .ok_or_else(|| "Use an exact absolute audio path returned by search_samples in this session; search again if it expired.".into())
    }
}

fn id(args: &Map<String, Value>, key: &str) -> Result<u64, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .filter(|&n| n != 0)
        .ok_or_else(|| format!("{key} must be an exact positive numeric ID from the project"))
}

pub(super) fn place(
    project: &mut Project,
    args: &Map<String, Value>,
    decoded: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let track_id = id(args, "track_id")?;
    let track = project
        .track(track_id)
        .ok_or_else(|| format!("Track ID {track_id} not found"))?;
    if !track.accepts_clips() {
        return Err(
            "Choose an unfrozen source track; returns, groups and VCAs cannot receive clips."
                .into(),
        );
    }
    if track.edit_group != 0 {
        return Err("This track belongs to an edit group. Place individual samples on a separate ungrouped track.".into());
    }
    let start = args
        .get("start_tick")
        .and_then(Value::as_u64)
        .ok_or("start_tick must be a nonnegative integer")?;
    let path = args
        .get("sample_path")
        .and_then(Value::as_str)
        .ok_or("sample_path required")?;
    let audio = decoded
        .get(path)
        .ok_or("No prepared audio for this sample")?;
    let frames = audio.frame_count();
    if frames == 0 || audio.sample_rate == 0 {
        return Err("Sample has no decodable audio".into());
    }
    let name = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Audio Clip");
    let tempo = project.tempo_map();
    let seconds = audio.duration_secs();
    // Limit accidental outliers from a mistaken frame/tick conversion. Large
    // numbers also lose tick precision during the tempo/seconds conversion.
    const MAX_END_SECS: f64 = 24.0 * 60.0 * 60.0;
    let start_secs = tempo.tick_to_seconds(start);
    let end_secs = start_secs + seconds;
    if !end_secs.is_finite() || end_secs > MAX_END_SECS {
        return Err("Place the sample within the first 24 hours of the project".into());
    }
    let end = tempo.seconds_to_tick(end_secs);
    let length = end.saturating_sub(start).max(1);
    let clip_id = project
        .add_audio_clip(track_id, name, path, start, length)
        .ok_or("Track cannot accept an audio clip")?;
    project
        .audio_clip_mut(track_id, clip_id)
        .expect("new clip")
        .source_window_secs = Some(seconds);
    *focus = Some((track_id, Some(clip_id)));
    Ok(
        json!({"track_id":track_id,"clip_id":clip_id,"name":name,"sample_path":path,
        "start_tick":start,"end_tick":start+length,"length_ticks":length,
        "source_window_secs":seconds,"source_frames":frames,"sample_rate":audio.sample_rate}),
    )
}

pub(super) fn inspect(project: &Project, args: &Map<String, Value>) -> Result<Value, String> {
    let tid = id(args, "track_id")?;
    let cid = id(args, "clip_id")?;
    let clip = project
        .audio_clip(tid, cid)
        .ok_or_else(|| format!("No audio clip {cid} on track {tid}"))?;
    let tempo = project.tempo_map();
    let gaps = clip.gap_ticks(&tempo, clip.start_tick, clip.end_tick());
    Ok(
        json!({"track_id":tid,"clip_id":cid,"name":clip.name,"sample_path":clip.file_path,
        "start_tick":clip.start_tick,"end_tick":clip.end_tick(),"length_ticks":clip.length_ticks,
        "start_secs":tempo.tick_to_seconds(clip.start_tick),"end_secs":tempo.tick_to_seconds(clip.end_tick()),
        "source_offset_secs":clip.offset_secs,"source_window_secs":clip.source_duration_secs(&tempo),
        "follow_tempo":clip.follow_tempo,"gain":clip.gain,"muted":clip.muted,
        "fade_in_ticks":clip.fade_in_ticks,"fade_out_ticks":clip.fade_out_ticks,
        "fade_in_offset_ticks":clip.fade_in_offset_ticks,"fade_out_offset_ticks":clip.fade_out_offset_ticks,
        "fade_in_curve":clip.fade_in_curve,"fade_out_curve":clip.fade_out_curve,
        "looped":clip.looped,"loop_length_ticks":clip.looped.then(|| clip.loop_cycle_ticks()),
        "warp_marker_count":clip.warp_markers.len(),"pitch_semitones":clip.pitch_semitones,
        "detune_cents":clip.detune_cents,"stretch_mode":clip.stretch_mode,
        "recording_errors":clip.recording_errors,
        "source_recording_gap_count":clip.recording_gaps.len(),
        "recording_gap_ticks":gaps.iter().take(64).collect::<Vec<_>>(),
        "recording_gap_ticks_approximate":clip.recording_gap_projection_approximate(&tempo),
        "recording_gap_ticks_more":gaps.len()>64,
        "visible_recording_gap_count":gaps.len(),
        "visible_recording_gap_count_capped":gaps.len()>=4096}),
    )
}

/// Chromatic counterpart to a drum pad: stage a referenced file, not embedded PCM.
pub(super) fn load_sampler(
    project: &mut Project,
    args: &Map<String, Value>,
    decoded: &HashMap<String, Arc<DecodedAudio>>,
    focus: &mut Option<(u64, Option<u64>)>,
) -> Result<Value, String> {
    let tid = id(args, "track_id")?;
    let root = parse_pitch(&args["root_note"])?;
    let one_shot = match args["play_mode"].as_str() {
        Some("one_shot") => true,
        Some("gated") => false,
        _ => return Err("play_mode must be gated or one_shot".into()),
    };
    let path = args["sample_path"].as_str().ok_or("sample_path required")?;
    let audio = decoded.get(path).ok_or("No prepared sample")?;
    if !(1..=daw_plugins::sampler::MAX_SAMPLE_FRAMES).contains(&audio.frame_count()) {
        return Err("Sample exceeds the Sampler frame limit or is empty".into());
    }
    let track = project
        .track_mut(tid)
        .filter(|t| t.accepts_clips())
        .ok_or("Choose an unfrozen instrument track")?;
    let cfg=track.clap_instrument.as_mut().filter(|c| c.plugin_id==daw_plugins::SAMPLER_ID).ok_or("First mount the built-in Sampler in the intended track's instrument slot; no instrument was replaced.")?;
    let base = daw_engine::sample_refs::pack_sampler_ref_state(
        &cfg.state_blob,
        &daw_engine::sample_refs::SampleRef::whole(path),
        None,
    );
    cfg.state_blob = update_builtin_state_blob(
        daw_plugins::SAMPLER_ID,
        &base,
        &[
            (0, f64::from(root)),
            (4, 0.),
            (5, f64::from(u8::from(one_shot))),
        ],
    )
    .ok_or("Could not update sample state")?
    .into();
    *focus = Some((tid, None));
    Ok(
        json!({"track_id":tid,"sample_path":path,"root_note":root,"play_mode":args["play_mode"],"playable_midi_range":[0,127],"frames":audio.frame_count(),"sample_rate":audio.sample_rate}),
    )
}
