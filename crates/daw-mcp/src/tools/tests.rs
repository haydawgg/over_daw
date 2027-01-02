use super::*;
use crate::test_support::write_test_stereo_wav;
use daw_core::{CommitKind, CommitOutcome, EditLog};
use std::path::PathBuf;

mod expression_placement;
mod interchange_review;
mod numeric_selectors;
mod protected_arrival;
mod recorded_takes;
mod song_session;
mod voice_setup;

pub(crate) struct TestHost {
    memory: SessionMemory,
    pub project: Project,
    pub project_path: Option<PathBuf>,
    pub edits: EditLog,
    pub preview: Option<BatchPreview>,
    pub discovered: Vec<DiscoveredClapPlugin>,
    pub playing: bool,
    pub playhead_tick: u64,
    pub metronome_enabled: bool,
    pub metronome_gain: f32,
    pub last_sync: EditSync,
    pub scan: PluginScanStatus,
    pub scans_started: usize,
}

impl Default for TestHost {
    fn default() -> Self {
        Self {
            memory: Default::default(),
            project: Project::demo_4bar(),
            project_path: None,
            edits: EditLog::default(),
            preview: None,
            discovered: Vec::new(),
            playing: false,
            playhead_tick: 0,
            metronome_enabled: false,
            metronome_gain: 0.5,
            last_sync: EditSync::NONE,
            scan: PluginScanStatus::Done,
            scans_started: 0,
        }
    }
}

impl LiveHostBackend for TestHost {
    fn project(&self) -> &Project {
        &self.project
    }

    fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    fn memory(&mut self) -> &mut SessionMemory {
        &mut self.memory
    }
    fn batch_preview(&mut self) -> &mut Option<BatchPreview> {
        &mut self.preview
    }

    fn edit_revision(&self) -> (u64, u64) {
        (0, self.edits.history().revision())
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
            undo_depth: self.edits.undo_len(),
            redo_depth: self.edits.redo_len(),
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

    fn set_live_params(&mut self, edit: &PluginParamEdit) -> Result<(), String> {
        self.mutate_project(
            EditSync::PLUGINS,
            "Co-Producer: set_plugin_params",
            Box::new(move |project, _focus| {
                edit.apply_to_project(project)?;
                Ok(Value::Null)
            }),
        )?;
        Ok(())
    }

    fn mutate_project(
        &mut self,
        sync: EditSync,
        label: &str,
        f: ProjectMutation<'_>,
    ) -> Result<Value, String> {
        let before = self.project.clone();
        let mut focus = None;
        match f(&mut self.project, &mut focus) {
            Ok(mut val) => {
                // The same commit the live host uses: one labeled step, no
                // step for a no-op, and the whole edit rolled back when it
                // would make the project unsaveable.
                let outcome = self.edits.commit(
                    &before,
                    &mut self.project,
                    CommitKind::Immediate,
                    Some(label),
                );
                if let CommitOutcome::Rejected(err) = outcome {
                    return Err(err);
                }
                self.last_sync = sync;
                super::add_phrase_news(&mut val, &self.edits.take_phrase_news());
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
            TransportCommand::SetLoopEnabled(en) => self.project.transport.loop_region.enabled = en,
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
            .edits
            .undo_project(&self.project)
            .ok_or_else(|| "nothing to undo".to_owned())?;
        self.project = prev;
        Ok(json!({ "undone": true }))
    }

    fn redo(&mut self) -> Result<Value, String> {
        let next = self
            .edits
            .redo_project(&self.project)
            .ok_or_else(|| "nothing to redo".to_owned())?;
        self.project = next;
        Ok(json!({ "redone": true }))
    }
}

#[test]
fn note_write_and_read_preserve_each_recorded_channel_including_chords() {
    let mut host = TestHost::default();
    let track = host.project.add_track("Harmony").unwrap();
    let args = json!({"track":track,"clip_start":"1.1.1","notes":[
        {"pitches":[62,71],"start":"0t","channel":2},
        {"pitch":65,"start":"960t","channel":15},
        {"pitch":69,"start":"1440t","channel":0},
        {"pitch":67,"start":"1920t","channel":null},
        {"pitch":60,"start":"2400t"}
    ]});
    let result = call_tool_with_discovery(&mut host, "write_midi_notes", &args).unwrap();
    let clip = result["clip_id"].as_u64().unwrap();
    let detail = call_tool_with_discovery(
        &mut host,
        "get_clip_detail",
        &json!({
            "track":track,"clip_id":clip,"include_notes":true
        }),
    )
    .unwrap();
    let channels: Vec<_> = detail["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["channel"].clone())
        .collect();
    assert_eq!(
        channels,
        vec![
            json!(2),
            json!(2),
            json!(15),
            json!(0),
            Value::Null,
            Value::Null
        ]
    );
    let before = host.project.clone();
    let bad = json!({"track":track,"clip_id":clip,"mode":"replace","notes":[{"pitch":62,"start":"0t","channel":16}]});
    assert!(call_tool_with_discovery(&mut host, "write_midi_notes", &bad).is_err());
    assert_eq!(host.project, before);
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
        let depth = host.edits.undo_len();
        let mut args = json!({"track":track, "clip_id":id, "lanes":{"snare":"....x"}});
        let err = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap_err();
        assert!(err.contains("replace_modified_midi"));
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), depth);
        args["replace_modified_midi"] = json!(true);
        call_tool(&mut host, "upsert_drum_pattern", &args).unwrap();
        let replaced = host.project.clip(track, id).unwrap();
        assert!(replaced.pattern_in_sync());
        assert!(replaced.notes.iter().any(|n| n.pitch == 38));
        assert!(!replaced.notes.iter().any(|n| n.pitch == 72));
        assert_eq!(host.edits.undo_len(), depth + 1);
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
    let depth = host.edits.undo_len();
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
        assert_eq!(host.edits.undo_len(), depth);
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
    let mut retry = call_tool(&mut host, "upsert_drum_pattern", &args).unwrap();
    // A direct call that changes nothing now says so, as batch rows do.
    assert_eq!(
        retry.as_object_mut().unwrap().remove("skipped").unwrap(),
        "No change to the current settings or content"
    );
    assert_eq!(retry, first);
    assert!(first.get("skipped").is_none());
    assert_eq!(host.project, before);
    assert_eq!(host.edits.undo_len(), 1);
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
    let depth = host.edits.undo_len();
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
        assert_eq!(host.edits.undo_len(), depth);
    }
}

#[test]
fn invalid_partial_loop_edit_never_syncs_or_records_history() {
    let mut host = TestHost::default();
    call_tool(&mut host, "set_tempo_meter_loop", &json!({"loop_bars":4})).unwrap();
    let before = host.project.clone();
    let depth = host.edits.undo_len();
    host.last_sync = EditSync::NONE;
    for start in ["5.1.1", "6.1.1"] {
        let err = call_tool(
            &mut host,
            "set_tempo_meter_loop",
            &json!({"loop_start":start}),
        )
        .unwrap_err();
        assert!(err.contains("loop_end"));
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), depth);
        assert_eq!(host.last_sync, EditSync::NONE);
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
    let depth = host.edits.undo_len();
    host.last_sync = EditSync::NONE;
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
    assert_eq!(host.edits.undo_len(), depth);
    assert_eq!(host.last_sync, EditSync::NONE);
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
    assert_eq!(host.edits.undo_len(), 1);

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
    let after = call_tool_with_discovery(&mut host, "get_clip_detail", &json!({ "track": "Keys" }))
        .unwrap();
    assert_eq!(after["notes"].as_array().unwrap().len(), 2);
    assert_eq!(after["notes"][1]["velocity"], 64);
}

#[test]
fn conflicting_transport_actions_are_atomic() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    for args in [
        json!({"action":"play","loop_enabled":false}),
        json!({"position":2,"metronome_enabled":true}),
    ] {
        assert!(handle_transport(&mut h, args.as_object().unwrap()).is_err());
    }
    assert_eq!(before, h.project);
    assert!(!h.playing);
    assert_eq!(h.playhead_tick, 0);
}

#[test]
fn legacy_whole_file_pads_count_against_the_rack_budget() {
    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("old.wav");
    let mono = vec![0.1; 480_000];
    write_test_stereo_wav(&sample, 48000, &mono, &mono);
    let mut h = TestHost::default();
    call_tool_with_discovery(
        &mut h,
        "create_track",
        &json!({"name":"Old Rack","plugin":"drum-rack"}),
    )
    .unwrap();
    let cfg = h
        .project
        .tracks
        .iter_mut()
        .find(|t| t.name == "Old Rack")
        .unwrap()
        .clap_instrument
        .as_mut()
        .unwrap();
    for i in 0..8 {
        cfg.state_blob = set_pad_sample_ref(
            &cfg.state_blob,
            i,
            &pad_metas(&cfg.state_blob)[i],
            SampleRef::whole(sample.to_string_lossy()),
        )
        .into();
    }
    let before = h.project.clone();
    let load = |pad| json!({"track":"Old Rack","pad":pad,"sample_path":sample});
    let err = call_tool_with_discovery(&mut h, "load_drum_rack_pad", &load(8)).unwrap_err();
    assert!(err.contains("4320000"), "{err}");
    assert_eq!(before, h.project);
    call_tool_with_discovery(&mut h, "load_drum_rack_pad", &load(0)).unwrap();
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
    let rack = host
        .project
        .tracks
        .iter()
        .find(|t| t.name == "Custom Rack")
        .unwrap()
        .clap_instrument
        .as_ref()
        .unwrap();
    assert_eq!(
        pad_sample_frames(&rack.state_blob).iter().sum::<usize>(),
        frames
    );
    for args in [
        json!({"track":"Custom Rack","pad":"kick","choke_group":5}),
        json!({"track":"Custom Rack","pad":"kick","start_frac":0.8,"end_frac":0.1}),
    ] {
        assert!(call_tool_with_discovery(&mut host, "load_drum_rack_pad", &args).is_err());
    }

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
fn first_context_is_bounded_and_never_starts_a_scan_or_edits() {
    let mut host = TestHost {
        scan: PluginScanStatus::NotRun,
        discovered: installed(150),
        ..Default::default()
    };
    let synth = ClapPluginConfig {
        plugin_name: "Keys".into(),
        bundle_path: "/private/synth".into(),
        plugin_id: "file:///private/plug".into(),
        state_blob: std::sync::Arc::from(*b"secret-state"),
        ..Default::default()
    };
    let fx = ClapPluginConfig {
        plugin_name: "Tape".into(),
        bypassed: true,
        ..Default::default()
    };
    host.project.tracks[0].clap_instrument = Some(synth);
    host.project.tracks[0].clap_effects = vec![fx.clone(); 10];
    host.project.master_effects = vec![ClapPluginConfig {
        plugin_name: "/private/master".into(),
        ..fx
    }];
    let before = host.project.clone();
    let undo = host.edits.undo_len();
    for (scan, expected) in [
        (PluginScanStatus::NotRun, "not_run"),
        (PluginScanStatus::Running, "running"),
        (PluginScanStatus::Done, "done"),
    ] {
        host.scan = scan;
        let ctx = call_tool(&mut host, "get_overdaw_context", &json!({})).unwrap();
        assert_eq!(ctx["app"]["version"], crate::SERVER_VERSION);
        assert_eq!(ctx["installed_catalog"]["scan"], expected);
        assert_eq!(ctx["song_plugin_slots"]["count"], 12);
        let slots = ctx["song_plugin_slots"]["items"].as_array().unwrap();
        assert_eq!(slots.len(), 8);
        assert_eq!(ctx["song_plugin_slots"]["truncated"], true);
        assert_eq!(slots[0]["role"], "master_effect");
        assert!(slots[0]["name"].is_null());
        assert!(slots[0]["track_id"].is_null());
        assert_eq!(slots[1]["name"], "Keys");
        assert_eq!(slots[2]["bypassed"], true);
        assert_eq!(slots[2]["effect_index"], 0);
        assert_eq!(host.scans_started, 0);
        let text = ctx.to_string();
        for omitted in [
            "/private",
            "secret-state",
            "state_blob",
            "bundle_path",
            "Plug 0",
        ] {
            assert!(!text.contains(omitted));
        }
        assert!(text.len() < 4096);
    }
    assert!(call_tool(&mut host, "get_overdaw_context", &json!({"rescan":true})).is_err());
    assert!(host.memory.context.is_empty());
    assert_eq!(host.project, before);
    assert_eq!(host.edits.undo_len(), undo);
}

#[test]
fn list_plugins_past_the_end_offset_neither_panics_nor_wraps_next_offset() {
    let mut host = TestHost {
        discovered: installed(150),
        ..TestHost::default()
    };
    let page = call_tool(&mut host, "list_plugins", &json!({ "offset": u64::MAX })).unwrap();
    assert_eq!(page["returned"], 0);
    assert!(page.get("next_offset").is_none(), "{page}");
}

#[test]
fn long_folder_names_are_cut_like_a_reopened_project_cuts_them() {
    let mut host = TestHost::default();
    let long = "f".repeat(300);
    let made = call_tool(
        &mut host,
        "create_track",
        &json!({"name": "Pad", "folder": long}),
    )
    .unwrap();
    let id = made["track_id"].as_u64().unwrap();
    let saved = host.project.track(id).unwrap().folder.clone();
    assert_eq!(saved.chars().count(), daw_core::MAX_FOLDER_CHARS);
    let reopened = Project::from_json(&host.project.to_json_pretty().unwrap()).unwrap();
    assert_eq!(reopened.track(id).unwrap().folder, saved);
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
    let builtins = crate::plugins::all_builtin_infos().len();
    assert_eq!(first["count"], builtins + 150);
    assert_eq!(first["returned"], 100);
    assert_eq!(first["next_offset"], 100);
    let entry = &first["plugins"][builtins];
    assert_eq!(entry["format"], "CLAP", "{entry}");
    assert!(entry.get("bundle_path").is_none() && entry.get("vendor").is_none());

    // A running scan is not started again.
    call_tool(&mut host, "list_plugins", &json!({})).unwrap();
    assert_eq!(host.scans_started, 1);

    host.scan = PluginScanStatus::Done;
    let rest = call_tool(&mut host, "list_plugins", &json!({ "offset": 100 })).unwrap();
    assert_eq!(rest["returned"], builtins + 50);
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

fn automated_compressors() -> TestHost {
    use daw_core::{AutomationLane, ParamLane};
    let mut host = TestHost::default();
    let cfg = resolve_plugin_config("compressor", &[], Some(false)).unwrap();
    let params = inspect_builtin_params(&cfg.plugin_id, &cfg.state_blob).unwrap();
    let lane = |slot, id| {
        let spec = params.iter().find(|p| p.id == id).unwrap();
        let mut lane = AutomationLane {
            enabled: true,
            ..Default::default()
        };
        lane.insert_point(0, 0.5);
        lane.insert_point(480, 0.25);
        ParamLane {
            slot,
            plugin_uid: 0,
            param_id: id,
            name: spec.name.clone(),
            min: spec.min,
            max: spec.max,
            stepped: spec.stepped,
            lane,
        }
    };
    let lanes = vec![lane(1, 5), lane(2, 5), lane(2, 0), lane(2, 1)];
    let track = &mut host.project.tracks[0];
    track.clap_effects = vec![cfg.clone(), cfg.clone()];
    track.param_automation = lanes.clone();
    host.project.master_effects = vec![cfg.clone(), cfg];
    host.project.master_param_automation = lanes;
    host.project.normalize_derived_state();
    host
}

#[test]
fn active_automation_blocks_direct_batch_and_preview_without_partial_edits() {
    let mut host = automated_compressors();
    let before = host.project.clone();
    for track in ["Lead Synth", "master"] {
        let args = json!({"track":track, "slot":"effect:1", "params":{"Attack":3, "Makeup":8}});
        let mut batch = json!({"actions":[
            {"tool":"set_track_mix", "args":{"track":"Lead Synth", "volume":0.3}},
            {"tool":"set_plugin_params", "args":args}
        ]});
        let error = call_tool(&mut host, "set_plugin_params", &args).unwrap_err();
        for detail in [
            "effect:1",
            "Makeup",
            "active automation",
            "disable_automation",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        for dry_run in [true, false] {
            batch["dry_run"] = json!(dry_run);
            let error = call_tool(&mut host, "batch", &batch).unwrap_err();
            assert!(error.contains("active automation"), "{error}");
        }
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), 0);
    }
}

#[test]
fn opt_in_is_slot_specific_reported_and_undoable_on_tracks_and_master() {
    for track in ["Lead Synth", "master"] {
        let mut host = automated_compressors();
        let before = host.project.clone();
        let args = json!({"track":track, "slot":"effect:1", "params":{"5":8, "Threshold":-23},
            "disable_automation":true});
        let direct = call_tool(&mut host, "set_plugin_params", &args).unwrap();
        assert_eq!(direct["disabled_automation"], json!([5, 0]));
        let edited = host.project.clone();
        let mut expected = before.clone();
        let (lanes, effects) = if track == "master" {
            (
                &mut expected.master_param_automation,
                &mut expected.master_effects,
            )
        } else {
            let track = expected.track_mut(before.tracks[0].id).unwrap();
            (&mut track.param_automation, &mut track.clap_effects)
        };
        lanes[1].lane.enabled = false;
        lanes[2].lane.enabled = false;
        let cfg = &mut effects[1];
        cfg.state_blob =
            update_builtin_state_blob(&cfg.plugin_id, &cfg.state_blob, &[(5, 8.), (0, -23.)])
                .unwrap()
                .into();
        assert_eq!(edited, expected);
        assert_eq!(host.edits.undo_len(), 1);
        call_tool(&mut host, "undo", &json!({})).unwrap();
        assert_eq!(host.project, before);

        let mut batch =
            json!({"dry_run":true,"actions":[{"tool":"set_plugin_params","args":args}]});
        let preview = call_tool(&mut host, "batch", &batch).unwrap();
        assert_eq!(
            preview["results"][0]["result"]["disabled_automation"],
            direct["disabled_automation"]
        );
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), 0);
        assert_eq!(host.edits.redo_len(), 1);
        batch["dry_run"] = json!(false);
        if let Some(id) = preview.get("preview_id") {
            batch["preview_id"] = id.clone();
        }
        let applied = call_tool(&mut host, "batch", &batch).unwrap();
        assert_eq!(applied["results"], preview["results"]);
        assert_eq!(host.project, edited);
        assert_eq!(host.edits.undo_len(), 1);
        call_tool(&mut host, "undo", &json!({})).unwrap();
        assert_eq!(host.project, before);
    }
}

#[test]
fn inactive_or_empty_lanes_do_not_block_or_change_and_opt_in_must_be_boolean() {
    let mut host = automated_compressors();
    let lanes = &mut host.project.master_param_automation;
    lanes[1].lane.enabled = false;
    lanes[2].lane.points.clear();
    let before = lanes.clone();
    let mut args = json!({"track":"master","slot":"effect:1","params":{"Makeup":4,"Threshold":-16},
        "disable_automation":"true"});
    let err = call_tool(&mut host, "set_plugin_params", &args).unwrap_err();
    assert!(err.contains("boolean"), "{err}");
    assert_eq!(host.edits.undo_len(), 0);
    args["disable_automation"] = json!(false);
    let result = call_tool(&mut host, "set_plugin_params", &args).unwrap();
    assert_eq!(result["disabled_automation"], json!([]));
    assert_eq!(host.project.master_param_automation, before);
}

#[test]
fn instrument_opt_in_leaves_same_param_id_on_inserts_active() {
    let mut host = automated_compressors();
    let track = &mut host.project.tracks[0];
    track.clap_instrument = Some(resolve_plugin_config("drums", &[], Some(true)).unwrap());
    let mut lane = track.param_automation[0].clone();
    lane.slot = 0;
    lane.plugin_uid = 0;
    lane.name = "Tom Tune".into();
    lane.min = 0.5;
    lane.max = 2.;
    track.param_automation.push(lane);
    host.project.normalize_derived_state();
    let before = host.project.clone();
    let mut args = json!({"track":"Lead Synth","params":{"Tom Tune":1.2}});
    let err = call_tool(&mut host, "set_plugin_params", &args).unwrap_err();
    assert!(
        err.contains("instrument") && err.contains("Tom Tune"),
        "{err}"
    );
    args["disable_automation"] = json!(true);
    let result = call_tool(&mut host, "set_plugin_params", &args).unwrap();
    assert_eq!(result["disabled_automation"], json!([5]));
    let lanes = &host.project.tracks[0].param_automation;
    assert!(lanes[0].lane.is_active());
    assert!(!lanes.last().unwrap().lane.enabled);
    call_tool(&mut host, "undo", &json!({})).unwrap();
    assert_eq!(host.project, before);
}

#[test]
fn resource_template_names_decode_once_within_each_path_segment() {
    let mut host = TestHost::default();
    let track = host.project.add_track("Café + Glass/clip/A").unwrap();
    let clip = host
        .project
        .add_clip(track, "Turn %20/2+B", 0, 3840)
        .unwrap();
    host.project.add_note(track, clip, 63, 75, 0, 240).unwrap();
    let name_uri = "overdaw://tracks/Caf%C3%A9%20%2B%20Glass%2Fclip%2FA";
    let named = read_resource(&mut host, name_uri).unwrap();
    assert_eq!(
        named,
        read_resource(&mut host, &format!("overdaw://tracks/{track}")).unwrap()
    );
    // '+' is literal in a path, %2520 denotes a literal '%20', and %2F does not split a name.
    let named_clip =
        read_resource(&mut host, &format!("{name_uri}/clip/Turn%20%2520%2F2+B")).unwrap();
    assert_eq!(
        named_clip,
        read_resource(&mut host, &format!("overdaw://tracks/{track}/clip/{clip}")).unwrap()
    );
    assert_eq!(named_clip["note_count"], 1);
    assert!(
        read_resource(&mut host, "overdaw://tracks/%FF")
            .unwrap_err()
            .contains("UTF-8")
    );
}

#[test]
fn parameter_aliases_are_atomic_and_echo_each_control_once() {
    let mut host = TestHost::default();
    let track = host.project.tracks[0].id;
    call_tool_with_discovery(
        &mut host,
        "mount_plugin",
        &json!({"track":track,"slot":"effect","plugin":"reverb","params":{"Mix":0.24}}),
    )
    .unwrap();
    let initial = host.project.clone();
    let revision = host.edit_revision();
    let args = json!({"track":track,"slot":"effect:0","params":{"4":0.82,"Mix":0.17}});
    let err = call_tool(&mut host, "set_plugin_params", &args).unwrap_err();
    assert!(
        err.contains("same parameter") && err.contains("ID 4") && err.contains("Mix"),
        "{err}"
    );
    for dry_run in [true, false] {
        let err = call_tool(
            &mut host,
            "batch",
            &json!({"dry_run":dry_run,"actions":[
                {"tool":"set_track_mix","args":{"track":track,"name":"Must roll back"}},
                {"tool":"set_plugin_params","args":args}
            ]}),
        )
        .unwrap_err();
        assert!(err.contains("same parameter"), "{err}");
        assert!(host.preview.is_none());
    }
    // Equal aliases are refused too: one control takes one selector.
    let err = call_tool(
        &mut host,
        "set_plugin_params",
        &json!({"track":track,"slot":"effect:0","params":{"4":0.52,"mix":0.52}}),
    )
    .unwrap_err();
    assert!(err.contains("same parameter"), "{err}");
    assert_eq!(host.project, initial);
    assert_eq!(host.edit_revision(), revision);
    let yes = call_tool(
        &mut host,
        "set_plugin_params",
        &json!({"track":track,"slot":"effect:0","params":{"mix":0.52}}),
    )
    .unwrap();
    assert_eq!(yes["updated"], json!([{"id":4,"value":0.52}]));
    assert_eq!(yes["readback_pending"], false);
    assert!((yes["params"][0]["value"].as_f64().unwrap() - 0.52).abs() < 1e-6);
    host.undo().unwrap();
    assert_eq!(host.project, initial);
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

#[test]
fn tool_edits_carry_their_label_into_history() {
    let mut host = TestHost::default();
    call_tool(&mut host, "set_tempo_meter_loop", &json!({ "bpm": 132.0 })).unwrap();
    assert_eq!(
        host.edits.undo_labels(&host.project),
        vec!["Co-Producer: set_tempo_meter_loop".to_owned()]
    );
    assert_eq!(host.last_sync, EditSync::TEMPO | EditSync::TRACKS);
    host.undo().unwrap();
    assert_eq!(
        host.edits.redo_labels(&host.project),
        vec!["Co-Producer: set_tempo_meter_loop".to_owned()]
    );
}

#[test]
fn batch_preview_validates_dependent_actions_without_committing() {
    let mut host = TestHost::default();
    let initial_tracks = host.project.tracks.len();
    let mut batch = json!({
        "dry_run": true,
        "actions": [
            { "tool": "create_track", "args": { "name": "Preview Rack", "plugin": "drum-rack" } },
            { "tool": "load_drum_rack_pad", "args": { "track": "Preview Rack", "pad": "kick", "clear": true } }
        ]
    });

    let preview = call_tool_with_discovery(&mut host, "batch", &batch).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["count"], 2);
    assert_eq!(preview["results"][1]["result"]["cleared"], true);

    batch["actions"][1]["args"]["pad"] = json!(999);
    assert!(call_tool_with_discovery(&mut host, "batch", &batch).is_err());

    batch["dry_run"] = json!("false");
    let error = call_tool_with_discovery(&mut host, "batch", &batch).unwrap_err();
    assert!(error.contains("`dry_run` must be boolean"), "{error}");
    assert_eq!(host.project.tracks.len(), initial_tracks);
    assert_eq!(host.edits.undo_len(), 0);
    assert_eq!(host.last_sync, EditSync::NONE);
}

#[test]
fn batch_rejects_oversized_action_list_without_editing() {
    let mut host = TestHost::default();
    let bpm = host.project.transport.bpm;
    let action = json!({ "tool": "set_tempo_meter_loop", "args": { "bpm": 90.0 } });
    let batch = json!({ "actions": vec![action; MAX_BATCH_ACTIONS + 1] });
    let error = call_tool_with_discovery(&mut host, "batch", &batch).unwrap_err();
    assert!(error.contains("exceeds the limit"));
    assert_eq!(host.project.transport.bpm, bpm);
    assert_eq!(host.edits.undo_len(), 0);
}

#[test]
fn preview_and_commit_reject_the_same_project_wide_note_budget() {
    let mut host = TestHost::default();
    let t = host.project.add_track("Repeating phrase").unwrap();
    let c = host.project.add_clip(t, "Phrase", 0, 960).unwrap();
    host.project.set_clip_looped(t, c, true);
    let iterations = daw_core::MAX_LOOP_ITERATIONS_PER_CLIP;
    host.project.resize_clip(t, c, 960 * iterations);
    let remaining =
        daw_core::MAX_COMPILED_NOTE_EVENTS as u128 - host.project.compiled_note_events();
    let notes = remaining / (2 * u128::from(iterations));
    for i in 0..notes {
        host.project.add_note(t, c, 60, 96, i as u64, 1).unwrap();
    }
    assert!(host.project.validate_loop_budgets().is_ok());
    let before = host.project.clone();
    let mut batch = json!({"actions": [
        {"tool":"write_midi_notes","args":{"track":t,"clip_id":c,"notes":[{"pitch":"D4","start":0}]}}
    ]});
    let real_error = call_tool_with_discovery(&mut host, "batch", &batch).unwrap_err();
    assert!(real_error.contains("compiled note events"), "{real_error}");
    batch["dry_run"] = json!(true);
    let preview_error = call_tool_with_discovery(&mut host, "batch", &batch).unwrap_err();
    assert_eq!(real_error, preview_error);
    assert_eq!(host.project, before);
    assert_eq!(host.edits.undo_len(), 0);
    assert_eq!(host.last_sync, EditSync::NONE);
}

fn stage_batch(host: &mut TestHost, actions: Value) -> Value {
    let preview = call_tool(host, "batch", &json!({"dry_run": true,"actions": actions})).unwrap();
    json!({"preview_id":preview["preview_id"],"actions":actions})
}

#[test]
fn preview_cannot_delete_a_different_track_after_name_reuse() {
    let mut host = TestHost::default();
    let a = host.project.tracks[0].id;
    let b = host.project.add_track("Spare").unwrap();
    host.project.rename_track(a, "Lead");
    let apply = stage_batch(
        &mut host,
        json!([{"tool":"delete_track","args":{"track":"Lead"}}]),
    );
    host.project.rename_track(a, "Original");
    host.project.rename_track(b, "Lead");
    let before = host.project.clone();
    let unbound = json!({"actions":apply["actions"]});
    assert!(
        call_tool(&mut host, "batch", &unbound)
            .unwrap_err()
            .contains("preview_id")
    );
    assert!(
        call_tool(&mut host, "batch", &apply)
            .unwrap_err()
            .contains("stale")
    );
    assert_eq!(host.project, before);
    assert_eq!(host.edits.undo_len(), 0);
    assert_eq!(host.last_sync, EditSync::NONE);
}

#[test]
fn intervening_edit_and_undo_invalidate_preview_even_on_identical_project() {
    let mut host = TestHost::default();
    let before = host.project.clone();
    let apply = stage_batch(
        &mut host,
        json!([{"tool":"create_track","args":{"name":"Pad"}}]),
    );
    call_tool(&mut host, "create_track", &json!({"name":"Bass"})).unwrap();
    host.undo().unwrap();
    assert_eq!(host.project, before);
    assert!(
        call_tool(&mut host, "batch", &apply)
            .unwrap_err()
            .contains("stale")
    );
    assert_eq!(host.edits.redo_len(), 1);
    assert_eq!(host.edits.undo_len(), 0);
}

#[test]
fn staged_batch_is_bound_to_exact_actions_single_use_and_preserves_transport() {
    let mut host = TestHost::default();
    let actions = json!([
        {"tool":"create_track","args":{"name":"Keys"}},
        {"tool":"set_track_mix","args":{"track":"Keys","volume":0.25}}
    ]);
    let obsolete = stage_batch(&mut host, actions.clone());
    let apply = stage_batch(&mut host, actions);
    let mut changed = apply.clone();
    changed["actions"][1]["args"]["volume"] = json!(1.0);
    for request in [&changed, &obsolete] {
        assert!(call_tool(&mut host, "batch", request).is_err());
    }
    assert_eq!(host.edits.undo_len(), 0);
    host.project.transport.playing = true;
    host.project.transport.playhead_tick = 720;
    let before = host.project.clone();
    let result = call_tool(&mut host, "batch", &apply).unwrap();
    assert_eq!(result["count"], 2);
    assert!(host.project.transport.playing);
    assert_eq!(host.project.transport.playhead_tick, 720);
    assert_eq!(
        host.project
            .tracks
            .iter()
            .find(|t| t.name == "Keys")
            .unwrap()
            .volume,
        0.25
    );
    assert!(call_tool(&mut host, "batch", &apply).is_err());
    assert_eq!(host.edits.undo_len(), 1);
    host.undo().unwrap();
    assert_eq!(host.project, before);
}

#[test]
fn selectors_cannot_expand_an_edit_or_clear_the_wrong_clip() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Keys").unwrap();
    let a = h.project.add_clip(t, "Motif", 0, 3840).unwrap();
    let b = h.project.add_clip(t, "Motif", 3840, 3840).unwrap();
    for c in [a, b] {
        h.project.add_note(t, c, 60, 99, 15, 120).unwrap();
    }
    let before = h.project.clone();
    for args in [
        json!({"track":t,"clip":"Motif","all":true,"delete":true}),
        json!({"track":t,"all":true,"delete":true}),
        json!({"track":t,"clip":a,"clip_id":b,"all":true,"delete":true}),
    ] {
        assert!(call_tool(&mut h, "edit_midi_notes", &args).is_err());
    }
    for bad in [json!([]), json!(["stale"]), json!([99999]), json!(null)] {
        for tool in ["quantize_notes", "transform_notes", "edit_midi_notes"] {
            let args = json!({"track":t,"clip":b,"operation":"transpose","semitones":3,"note_ids":bad,"pitch_filter":60,"delete":true});
            assert!(call_tool(&mut h, tool, &args).is_err());
            let batch = json!({"dry_run":true,"actions":[{"tool":tool,"args":args}]});
            assert!(call_tool(&mut h, "batch", &batch).is_err());
        }
    }
    assert_eq!(h.project, before);
    assert_eq!(h.edits.undo_len(), 0);
    call_tool(
        &mut h,
        "write_midi_notes",
        &json!({"track":t,"clip":b,"mode":"clear"}),
    )
    .unwrap();
    assert_eq!(h.project.clip(t, a).unwrap().notes.len(), 1);
    assert!(h.project.clip(t, b).unwrap().notes.is_empty());
}

#[test]
fn controller_loss_requires_consent_and_appears_in_the_preview() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "CC", 0, 3840).unwrap();
    let id = h.project.allocate_id();
    let clip = h.project.clip_mut(t, c).unwrap();
    clip.control_events.push(daw_core::MidiControlPoint {
        id,
        tick: 100,
        kind: daw_core::MidiControlKind::ControlChange(1),
        value: 45,
        channel: None,
    });
    clip.takes.push(Default::default());
    let before = h.project.clone();
    let mut args = json!({"track":t,"clip_id":c,"mode":"clear"});
    assert!(
        call_tool(&mut h, "write_midi_notes", &args)
            .unwrap_err()
            .contains("discard_clip_data")
    );
    assert_eq!(h.project, before);
    args["discard_clip_data"] = json!(true);
    let staged = call_tool(
        &mut h,
        "batch",
        &json!({"dry_run":true,"actions":[{"tool":"write_midi_notes","args":args}]}),
    )
    .unwrap();
    let details = staged["changes"].to_string();
    assert!(
        details.contains("Controllers 1 → 0") && details.contains("Takes 1 → 0"),
        "{details}"
    );
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":staged["preview_id"]}),
    )
    .unwrap();
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn drum_round_trip_and_sparse_changes_preserve_custom_groove() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Kit").unwrap();
    let args = json!({"track":t,"lanes":{"kick":[{"step":0,"velocity":73,"chance":37,"repeats":2,"accent":true,"nudge":11}],"snare":"....x"}});
    let c = call_tool(&mut h, "upsert_drum_pattern", &args).unwrap()["clip_id"]
        .as_u64()
        .unwrap();
    let before = h.project.clone();
    let q = json!({"track":t,"clip":c,"lane":"kick","include_hits":true,"include_notes":false});
    let read = call_tool(&mut h, "get_clip_detail", &q).unwrap();
    assert_eq!(read["notes"], json!([]));
    assert!(read["pattern"]["variations"]["A"].get("snare").is_none());
    assert_eq!(read["pattern"]["hits"]["A"]["kick"][0]["chance"], 37);
    for key in ["hits", "variations"] {
        call_tool(
            &mut h,
            "upsert_drum_pattern",
            &json!({"track":t,"clip_id":c,"variations":read["pattern"][key]}),
        )
        .unwrap();
        assert_eq!(h.project, before);
    }
    call_tool(
        &mut h,
        "edit_drum_hits",
        &json!({"track":t,"clip_id":c,"hits":[{"lane":"kick","step":0,"velocity":76}]}),
    )
    .unwrap();
    let patched = call_tool(&mut h, "get_clip_detail", &q).unwrap();
    let mut expected = read["pattern"]["hits"].clone();
    expected["A"]["kick"][0]["velocity"] = json!(76);
    assert_eq!(patched["pattern"]["hits"], expected);
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn focused_read_and_delta_stay_small_and_never_scan() {
    let mut h = TestHost {
        scan: PluginScanStatus::NotRun,
        ..Default::default()
    };
    while h.project.tracks.len() < 32 {
        let t = h.project.add_track("Backing Vocal").unwrap();
        for i in 0..16 {
            h.project.add_clip(t, "Phrase", 3840 * i, 3840).unwrap();
        }
    }
    let q = call_tool(&mut h, "get_musical_context", &json!({"track":1})).unwrap();
    let size = crate::protocol::tool_call_response(json!(1), Ok(q.clone()))
        .result
        .unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .len();
    println!("Focused context {size} bytes");
    assert!(size < 8192);
    assert_eq!(q["track_count"], 32);
    call_tool(&mut h, "set_track_mix", &json!({"track":1,"pan":0.33})).unwrap();
    let d = call_tool(&mut h, "get_musical_context", &json!({"since":q["cursor"]})).unwrap();
    assert_eq!(d["total"], 1);
    assert_eq!(d["changes"][0]["track_id"], 1);
    assert_eq!(h.scans_started, 0);
}

#[test]
fn context_leaves_muted_clips_out_of_the_notes_and_the_key() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Keys").unwrap();
    let heard = h.project.add_clip(t, "Heard", 0, 3840).unwrap();
    let muted = h.project.add_clip(t, "Muted", 0, 3840).unwrap();
    for i in 0..8u8 {
        let at = u64::from(i) * 480;
        let c_major = [60, 64, 67, 72, 65, 69, 71, 60][usize::from(i)];
        let f_sharp = [66, 70, 73, 78, 71, 75, 77, 66][usize::from(i)];
        h.project.add_note(t, heard, c_major, 100, at, 480).unwrap();
        for _ in 0..3 {
            h.project.add_note(t, muted, f_sharp, 127, at, 480).unwrap();
        }
    }
    let args = json!({"track":t,"start":"1.1.1","bars":1});
    h.project.clip_mut(t, muted).unwrap().muted = true;
    let q = call_tool(&mut h, "get_musical_context", &args).unwrap();
    assert_eq!(q["notes"].as_array().unwrap().len(), 8, "{q:#}");
    assert!(
        q["key_estimate"].as_str().unwrap().starts_with("C "),
        "{q:#}"
    );
    let row = q["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == t)
        .unwrap();
    assert_eq!(q["clip_columns"][4], "muted");
    let flags: Vec<_> = row["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c[0].as_u64().unwrap(), c[4].as_bool().unwrap()))
        .collect();
    assert_eq!(flags, [(heard, false), (muted, true)]);
}

#[test]
fn a_paged_change_list_never_skips_a_change() {
    let mut h = TestHost::default();
    for i in 0..6 {
        h.project.add_track(format!("T{i}")).unwrap();
    }
    let ids: Vec<u64> = h.project.tracks.iter().map(|t| t.id).collect();
    let read = |h: &mut TestHost, args: Value| call_tool(h, "get_musical_context", &args);
    let start = read(&mut h, json!({})).unwrap()["cursor"].clone();
    for &id in &ids {
        h.project.track_mut(id).unwrap().pan = 0.5;
    }
    let seen = |page: &Value| -> Vec<u64> {
        page["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["track_id"].as_u64().unwrap())
            .collect()
    };
    let mut since = start.clone();
    let first = read(&mut h, json!({"since":since,"limit":4})).unwrap();
    let mut all = seen(&first);
    assert_eq!(first["next_offset"], 4);
    // Following the returned cursor is what an agent does.
    since = first["cursor"].clone();
    // An edit between two pages waits for the next read. It must not shift
    // this list or disappear.
    h.project.track_mut(ids[0]).unwrap().volume = 0.25;
    let mut offset = first["next_offset"].clone();
    while !offset.is_null() {
        let page = read(&mut h, json!({"since":since,"offset":offset,"limit":4})).unwrap();
        assert_eq!(page["total"], first["total"]);
        all.extend(seen(&page));
        since = page["cursor"].clone();
        offset = page["next_offset"].clone();
    }
    assert_eq!(all, ids);
    assert_ne!(since, start);
    let later = read(&mut h, json!({"since":since})).unwrap();
    assert_eq!(seen(&later), [ids[0]]);
    // The next list starts from here, so there is nothing to continue yet.
    let error = read(&mut h, json!({"since":later["cursor"],"offset":4})).unwrap_err();
    assert!(error.contains("Omit offset"), "{error}");
}

#[test]
fn a_change_made_between_two_context_pages_is_reported_later() {
    let mut h = TestHost::default();
    for i in 0..6 {
        h.project.add_track(format!("T{i}")).unwrap();
    }
    let edited = h.project.tracks[0].id;
    let first = call_tool(&mut h, "get_musical_context", &json!({"limit":2})).unwrap();
    // The first page already showed this track as it was.
    h.project.track_mut(edited).unwrap().muted = true;
    let second = call_tool(
        &mut h,
        "get_musical_context",
        &json!({"limit":2,"offset":2}),
    )
    .unwrap();
    assert_eq!(second["cursor"], first["cursor"]);
    let changes = call_tool(
        &mut h,
        "get_musical_context",
        &json!({"since":second["cursor"]}),
    )
    .unwrap();
    assert_eq!(changes["changes"][0]["track_id"], edited);
}

#[test]
fn clips_mute_and_unmute_without_losing_anything() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Keys").unwrap();
    let c = h.project.add_clip(t, "Verse", 0, 3840).unwrap();
    h.project.add_note(t, c, 60, 100, 0, 480).unwrap();
    let a = h
        .project
        .add_audio_clip(t, "Take", "a.wav", 0, 960)
        .unwrap();
    let before = h.project.clone();
    for (tool, clip) in [("edit_clips", c), ("edit_audio_clips", a)] {
        let args = json!({"track":t,"clip_id":clip,"operation":"mute"});
        let staged = call_tool(
            &mut h,
            "batch",
            &json!({"dry_run":true,"actions":[{"tool":tool,"args":args}]}),
        )
        .unwrap();
        assert_eq!(h.project, before);
        assert!(
            staged["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["clip_id"] == clip && row["details"].to_string().contains("Mute")),
            "{staged:#}"
        );
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":staged["preview_id"]}),
        )
        .unwrap();
        let mut expected = before.clone();
        if clip == c {
            expected.clip_mut(t, c).unwrap().muted = true;
        } else {
            expected.audio_clip_mut(t, a).unwrap().muted = true;
        }
        assert_eq!(h.project, expected);
        let args = json!({"track":t,"clip_id":clip,"operation":"unmute"});
        assert_eq!(call_tool(&mut h, tool, &args).unwrap()["muted"], false);
        assert_eq!(h.project, before);
        h.undo().unwrap();
        assert_eq!(h.project, expected);
        h.undo().unwrap();
        assert_eq!(h.project, before);
    }
}

#[test]
fn a_full_set_of_directions_never_evicts_the_selected_or_oldest_preview() {
    let mut host = TestHost::default();
    let args = json!({"dry_run":true,"keep_previous":true,"actions":[{"tool":"create_track","args":{"name":"Idea"}}]});
    let mut ids = vec![];
    for _ in 0..4 {
        ids.push(call_tool(&mut host, "batch", &args).unwrap()["preview_id"].clone());
    }
    select_preview(&mut host, ids[0].as_str().unwrap()).unwrap();
    let before = call_tool(&mut host, "get_preview_status", &json!({})).unwrap();
    let err = call_tool(&mut host, "batch", &args).unwrap_err();
    let response = crate::protocol::tool_call_response(json!(1), Err(err))
        .result
        .unwrap();
    let error = &response["structuredContent"];
    assert_eq!(error["code"], "preview_capacity");
    for (row, id) in error["occupied"].as_array().unwrap().iter().zip(&ids) {
        assert_eq!(&row["preview_id"], id);
    }
    assert_eq!(error["occupied"].as_array().unwrap().len(), 4);
    assert_eq!(
        before,
        call_tool(&mut host, "get_preview_status", &json!({})).unwrap()
    );
    assert_eq!(host.memory().history().count(), 0);
    assert_eq!(host.edits.undo_len(), 0);
    call_tool(&mut host, "discard_preview", &json!({"preview_id":ids[1]})).unwrap();
    let next = call_tool(&mut host, "batch", &args).unwrap();
    assert_eq!(next["direction"], "B");
    assert_ne!(next["preview_id"], ids[1]);
}

#[test]
fn one_proposal_can_be_approved_by_id_and_other_ids_expire() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    let mut ids = Vec::new();
    for name in ["Brass", "Strings", "Choir"] {
        let p=call_tool(&mut h,"batch",&json!({"dry_run":true,"keep_previous":true,"label":name,"actions":[{"tool":"create_track","args":{"name":name}}]})).unwrap();
        ids.push(json!({"preview_id":p["preview_id"]}));
    }
    assert_eq!(h.project, before);
    call_tool(&mut h, "discard_preview", &ids[1]).unwrap();
    let pending = call_tool(&mut h, "get_preview_status", &json!({})).unwrap();
    assert_eq!(pending["previews"][1]["direction"], "C");
    assert_eq!(pending["previews"][1]["selected"], true);
    let replacement = call_tool(
        &mut h,
        "batch",
        &json!({"dry_run":true,"keep_previous":true,
        "label":"Piano","actions":[{"tool":"create_track","args":{"name":"Piano"}}]}),
    )
    .unwrap();
    assert_eq!(replacement["direction"], "B");
    assert_ne!(replacement["preview_id"], ids[1]["preview_id"]);
    assert!(call_tool(&mut h, "apply_preview", &ids[1]).is_err());
    call_tool(&mut h, "apply_preview", &ids[0]).unwrap();
    for (arg, status) in ids.iter().zip(["applied", "discarded", "replaced"]) {
        assert_eq!(
            call_tool(&mut h, "get_preview_status", arg).unwrap()["status"],
            status
        );
        assert!(call_tool(&mut h, "apply_preview", arg).is_err());
    }
    assert_eq!(h.edits.undo_len(), 1);
    assert_eq!(h.project.tracks.last().unwrap().name, "Brass");
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn batch_errors_identify_the_action_and_roll_back() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    assert!(
        call_tool(
            &mut h,
            "set_track_mix",
            &json!({"track":"master","muted":true})
        )
        .is_err()
    );
    let mut actions = vec![json!({"tool":"set_track_mix","args":{"track":1,"pan":0.5}}); 10];
    actions[7]["args"]["track"] = json!(99999);
    let err = call_tool(&mut h, "batch", &json!({"actions":actions}));
    let response = crate::protocol::tool_call_response(json!(1), err)
        .result
        .unwrap();
    assert_eq!(response["structuredContent"]["action"], 8);
    assert_eq!(
        response["structuredContent"]["path"],
        "actions[7].args.track"
    );
    assert_eq!(h.project, before);
}

#[test]
fn section_variation_uses_new_ids_and_undo_restores_the_song() {
    let mut h = TestHost::default();
    let marker = h.project.add_section(0, "Chorus");
    let before = h.project.clone();
    let p=call_tool(&mut h,"batch",&json!({"dry_run":true,"actions":[
        {"tool":"duplicate_section","args":{"marker_id":marker}},
        {"tool":"edit_midi_notes","args":{"track":1,"clip_id":{"from_action":"1/clips/0/clip_id"},"start_from":"4.1.1","velocity":55}}
    ]})).unwrap();
    assert_eq!(h.project, before);
    let c = p["results"][0]["result"]["clips"][0]["clip_id"]
        .as_u64()
        .unwrap();
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":p["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.sections().len(), 2);
    assert!(
        h.project
            .clip(1, c)
            .unwrap()
            .notes
            .iter()
            .any(|n| n.velocity == 55)
    );
    assert_eq!(h.project.tracks[0].clips[0], before.tracks[0].clips[0]);
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn mix_automation_audio_clip_and_groove_actions_share_one_undo() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Chords").unwrap();
    let c = h.project.add_clip(t, "Keys", 0, 3840).unwrap();
    let src = h.project.add_clip(t, "Pulse", 0, 3840).unwrap();
    let audio = h
        .project
        .add_audio_clip(t, "Loop", "loop.wav", 0, 3840)
        .unwrap();
    for pitch in [60, 64, 67] {
        h.project.add_note(t, c, pitch, 100, 27, 240).unwrap();
    }
    h.project.add_note(t, src, 36, 127, 0, 240).unwrap();
    let before = h.project.clone();
    let q = call_tool(&mut h, "analyze_harmony", &json!({"track":t})).unwrap();
    assert_eq!(q["bars"][0]["triad"], "C major");
    let r=call_tool(&mut h,"batch",&json!({"actions":[
        {"tool":"mix_snapshot","args":{"operation":"capture","slot":"A"}},
        {"tool":"set_track_mix","args":{"track":t,"pan":0.75}},
        {"tool":"mix_snapshot","args":{"operation":"recall","slot":"A"}},
        {"tool":"edit_automation","args":{"track":t,"lane":"volume","points":[{"position":0,"value":0.2},{"position":"2.1.1","value":1.0}]}},
        {"tool":"edit_audio_clips","args":{"track":t,"clip_id":audio,"operation":"stretch","length":"2 bars"}},
        {"tool":"edit_audio_clips","args":{"track":t,"clip_id":audio,"operation":"fade","fade_in":"1/4"}},
        {"tool":"apply_groove","args":{"track":t,"clip_id":c,"source_track":t,"source_clip":src,"source_pitch":36}},
        {"tool":"edit_clips","args":{"track":t,"clip_id":c,"operation":"duplicate","position":"3.1.1"}}
    ]})).unwrap();
    assert_eq!(r["results"][6]["result"]["moved"], 3);
    assert_eq!(
        h.project.track(t).unwrap().pan,
        before.track(t).unwrap().pan
    );
    assert!(h.project.track(t).unwrap().volume_automation.is_active());
    assert_eq!(h.project.audio_clip(t, audio).unwrap().length_ticks, 7680);
    assert_eq!(h.project.audio_clip(t, audio).unwrap().fade_in_ticks, 960);
    assert_eq!(h.project.track(t).unwrap().clips.len(), 3);
    assert_eq!(h.edits.undo_len(), 1);
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn clip_pages_and_bar_windows_use_clip_local_ticks_and_repeat_boundedly() {
    let mut h = TestHost::default();
    let t = h.project.add_track("Loop").unwrap();
    let c = h.project.add_clip(t, "Loop", 3840, 7680).unwrap();
    for i in 0..8 {
        h.project.add_note(t, c, 60, 100, i * 960, 240).unwrap();
    }
    let page = call_tool(
        &mut h,
        "get_clip_detail",
        &json!({"track":t,"clip_id":c,"start":"2.1.1","bars":1,"offset":1,"limit":2}),
    )
    .unwrap();
    assert_eq!(page["note_count"], 4);
    assert_eq!(page["notes"][0]["start_tick"], 4800);
    assert_eq!(page["next_offset"], 3);
    h.project.set_clip_looped(t, c, true);
    h.project.resize_clip(t, c, 7680 * 4 + 480);
    let clip = h.project.clip(t, c).unwrap();
    for (start, end) in [
        (0, 1),
        (480, 1200),
        (7480, 8000),
        (15000, 30000),
        (30720, 31680),
    ] {
        let mut expected = clip
            .effective_note_occurrences()
            .into_iter()
            .filter(|(_, x, y)| *x < end && *y > start)
            .collect::<Vec<_>>();
        expected.sort_by_key(|(_, x, _)| *x);
        assert_eq!(
            clip.note_occurrences_in(start, end).collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn plugin_automation_and_snapshot_proposals_disclose_targets() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    let p=call_tool(&mut h,"batch",&json!({"dry_run":true,"description":"Listen for the compressor opening up.","actions":[
        {"tool":"mix_snapshot","args":{"operation":"capture","slot":"B"}},
        {"tool":"mount_plugin","args":{"track":1,"slot":"effect","plugin":"compressor"}},
        {"tool":"edit_automation","args":{"track":1,"lane":"parameter","slot":"effect","param_id":5,"points":[{"position":0,"value":0.2},{"position":"3.1.1","value":0.8}]}}
    ]})).unwrap();
    let id = json!({"preview_id":p["preview_id"]});
    let info = call_tool(&mut h, "get_preview_status", &id).unwrap();
    assert!(info["description"].as_str().unwrap().contains("compressor"));
    assert!(info["changes"].to_string().contains("Mix B captured"));
    assert!(info["changes"].to_string().contains("Makeup"));
    call_tool(&mut h, "apply_preview", &id).unwrap();
    let track = h.project.track(1).unwrap();
    let lane = &track.param_automation[0];
    assert!(lane.lane.is_active());
    assert_eq!(lane.plugin_uid, track.clap_effects[0].uid);
    assert_ne!(lane.plugin_uid, 0);
    h.undo().unwrap();
    assert_eq!(h.project, before);
}

#[test]
fn deferred_batch_numeric_values_must_still_pass_the_schema() {
    let mut h = TestHost::default();
    let before = h.project.clone();
    let result = call_tool(
        &mut h,
        "batch",
        &json!({"dry_run":true,"actions":[
            {"tool":"create_track","args":{"name":"Extra"}},
            {"tool":"set_track_mix","args":{"track":1,"volume":{"from_action":"1/track_id"}}}
        ]}),
    );
    assert!(result.is_err());
    assert_eq!(h.project, before);
    assert!(h.preview.is_none());
}

#[test]
fn fresh_track_reference_works_even_when_the_name_already_exists() {
    let mut h = TestHost::default();
    let original = h.project.tracks[0].clone();
    let result=call_tool(&mut h,"batch",&json!({"actions":[
        {"tool":"create_track","args":{"name":original.name}},
        {"tool":"write_midi_notes","args":{"track":{"from_action":"1/track_id"},"notes":[{"start":0,"pitch":"D4"}]}}
    ]})).unwrap();
    assert_eq!(
        result["results"][0]["result"]["id"],
        result["results"][1]["result"]["track_id"]
    );
    assert_eq!(h.project.tracks[0], original);
}

#[test]
fn linked_audio_move_previews_and_moves_both_mics_or_changes_neither() {
    let mut h = TestHost::default();
    let a = h.project.add_track("Near").unwrap();
    let b = h.project.add_track("Far").unwrap();
    let x = h.project.add_audio_clip(a, "A", "a.wav", 0, 960).unwrap();
    let y = h.project.add_audio_clip(b, "B", "b.wav", 0, 960).unwrap();
    h.project.track_mut(a).unwrap().edit_group = 1;
    h.project.track_mut(b).unwrap().edit_group = 1;
    let args = json!({"track":a,"clip_id":x,"operation":"move","position":{"ticks":960}});
    let batch = json!({"dry_run":true,"actions":[{"tool":"edit_audio_clips","args":args}]});
    let before = h.project.clone();
    let preview = call_tool(&mut h, "batch", &batch).unwrap();
    assert_eq!(h.project, before);
    call_tool(
        &mut h,
        "apply_preview",
        &json!({"preview_id":preview["preview_id"]}),
    )
    .unwrap();
    assert_eq!(h.project.audio_clip(a, x).unwrap().start_tick, 960);
    assert_eq!(h.project.audio_clip(b, y).unwrap().start_tick, 960);
    h.undo().unwrap();
    assert_eq!(h.project, before);
    // Stacking a clip at the destination would prevent subsequent grouped
    // edits from identifying the pair. Direct and preview roll back alike.
    let blocker = h
        .project
        .add_audio_clip(b, "Other mic take", "r.wav", 960, 960)
        .unwrap();
    let blocked = h.project.clone();
    assert!(call_tool(&mut h, "edit_audio_clips", &args).is_err());
    assert!(call_tool(&mut h, "batch", &batch).is_err());
    assert_eq!(h.project, blocked);
    h.project
        .track_mut(b)
        .unwrap()
        .audio_clips
        .retain(|c| c.id != blocker);
    // Muting one mic alone would leave the other sounding, so both follow.
    let mute = json!({"track":a,"clip_id":x,"operation":"mute"});
    call_tool(&mut h, "edit_audio_clips", &mute).unwrap();
    assert!(h.project.audio_clip(a, x).unwrap().muted);
    assert!(h.project.audio_clip(b, y).unwrap().muted);
    h.undo().unwrap();
    // Unsupported operations on a linked pair must not edit just one side.
    let before = h.project.clone();
    let resize = json!({"track":a,"clip_id":x,"operation":"resize","length":{"ticks":480}});
    call_tool(&mut h, "edit_audio_clips", &resize).unwrap();
    assert_eq!(h.project.audio_clip(a, x).unwrap().length_ticks, 480);
    assert_eq!(h.project.audio_clip(b, y).unwrap().length_ticks, 480);
    h.undo().unwrap();
    let stretch = json!({"track":a,"clip_id":x,"operation":"stretch","length":{"ticks":480}});
    assert!(call_tool(&mut h, "edit_audio_clips", &stretch).is_err());
    assert_eq!(h.project, before);
    h.project.audio_clip_mut(b, y).unwrap().start_tick = 10;
    let before = h.project.clone();
    assert!(call_tool(&mut h, "edit_audio_clips", &args).is_err());
    assert!(call_tool(&mut h, "batch", &batch).is_err());
    assert_eq!(h.project, before);
}

mod audit_fixes;
mod coproducer_fixes;
mod linked_phrases;
mod musical_integrity;

mod timeline_audio;

mod beat_eval;
mod beat_report;
mod drum_grids;
mod sound_tools;

mod arrangement_readback;

#[test]
fn orientation_tracks_revisions_and_keeps_choices() {
    let mut h = headless::HeadlessHost::new(headless::HeadlessHost::empty_project(), None, vec![]);
    let ctx =
        |h: &mut headless::HeadlessHost| call_tool(h, "get_overdaw_context", &json!({})).unwrap();
    let initial = ctx(&mut h);
    assert_eq!(initial["host"], "headless");
    assert_eq!(initial["access"]["can_compare"], false);
    assert_eq!(initial["access"]["can_analyze"], true);
    call_tool(&mut h, "set_tempo_meter_loop", &json!({"bpm":132})).unwrap();
    assert_ne!(
        initial["project"]["edit_revision"],
        ctx(&mut h)["project"]["edit_revision"]
    );
    for i in 0..4 {
        let c = ctx(&mut h);
        assert!(
            c["next"]["edit_workflow"]
                .as_str()
                .unwrap()
                .contains("keep_previous:true")
        );
        call_tool(&mut h,"batch",&json!({"dry_run":true,"keep_previous":true,"actions":[{"tool":"set_tempo_meter_loop","args":{"bpm":124+i}}]})).unwrap();
        let c = ctx(&mut h);
        assert_eq!(c["previews"]["pending"], i + 1);
        assert_eq!(c["next"]["first"], "get_preview_status");
    }
    assert_eq!(ctx(&mut h)["previews"]["free"], 0);
    assert_eq!(h.project().transport.bpm, 132.);
}
