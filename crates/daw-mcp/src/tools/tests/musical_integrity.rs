use super::*;
fn result(h: &mut TestHost, name: &str, args: Value) -> Value {
    let req=serde_json::from_value(json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    crate::protocol::handle_request(h, req)
        .unwrap()
        .result
        .unwrap()
}
fn rpc(h: &mut TestHost, name: &str, args: Value) -> Value {
    let res = result(h, name, args);
    assert_eq!(res["isError"], false, "{name}: {res}");
    serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap()
}
fn bounce(h: &mut TestHost, p: &Path, range: &str) -> Value {
    rpc(
        h,
        "bounce_and_analyze",
        json!({"range":range,"format":"float32","tail_secs":0.0,"sample_rate":48000,"output_path":p,"analyze_tracks":false}),
    )
}
fn reopen(h: &mut TestHost) {
    let data = h.project.to_json_pretty().unwrap();
    h.project = Project::from_json(&data).unwrap();
}
fn empty() -> TestHost {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h
}
fn sine(freq: f32, n: usize, sr: f32) -> Vec<f32> {
    (0..n)
        .map(|i| (i as f32 * freq * std::f32::consts::TAU / sr).sin() * 0.4)
        .collect()
}
fn sample_peak(data: &[f32]) -> f32 {
    data.iter().fold(0.0, |acc, s| acc.max(s.abs()))
}
fn full_bounce(host: &mut TestHost, file: &Path, stems: bool) -> Value {
    rpc(
        host,
        "bounce_and_analyze",
        json!({"range":"song","format":"float32","tail_secs":0.0,"sample_rate":48000,"output_path":file,"analyze_tracks":stems}),
    )
}

fn peak(v: &Value) -> f64 {
    v["mix"]["peak_amplitude"].as_f64().unwrap()
}
#[test]
fn quantize_keeps_final_fill_in_midi_export_and_undo() {
    let mut h = empty();
    let t = h.project.add_track("Fill").unwrap();
    let c = h.project.add_clip(t, "Bar", 0, 3840).unwrap();
    h.project.add_note(t, c, 46, 110, 740, 120).unwrap();
    h.project.add_note(t, c, 42, 110, 3800, 30).unwrap();
    assert!(!h.project.clip(t, c).unwrap().looped);
    let notes = |h: &TestHost| {
        h.project
            .clip(t, c)
            .unwrap()
            .effective_note_occurrences()
            .iter()
            .map(|(n, s, _)| (n.pitch, *s))
            .collect::<Vec<_>>()
    };
    let midi_dir = tempfile::tempdir().unwrap();
    let smf = |h: &TestHost, name: &str| {
        let dst = midi_dir.path().join(name);
        daw_core::midi::export_project_to_midi_file(&h.project, &dst).unwrap();
        let parsed = daw_core::midi::import_midi_file(&dst).unwrap();
        parsed
            .tracks
            .iter()
            .flat_map(|t| {
                t.notes
                    .iter()
                    .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
            })
            .collect::<Vec<_>>()
    };

    let before = smf(&h, "before.mid");
    let count = notes(&h).len();
    let result = rpc(
        &mut h,
        "quantize_notes",
        json!({"track":t,"clip":c,"grid":"1/16"}),
    );
    assert_eq!(result["moved"], 1);
    let after = smf(&h, "after.mid");
    assert_eq!(after.len(), count);
    assert!(after.contains(&(42, 3800, 30)));
    assert!(after.contains(&(46, 720, 120)));
    rpc(&mut h, "undo", json!({}));
    assert_eq!(smf(&h, "undo.mid"), before);
}
#[test]
fn mount_and_eq_require_unambiguous_valid_targets() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = empty();
    let created = rpc(
        &mut h,
        "create_track",
        json!({"name":"Keys","plugin":"fm-keys"}),
    );
    let t = created["track_id"].as_u64().unwrap();
    let c = h.project.add_clip(t, "Notes", 0, 3840).unwrap();
    h.project.add_note(t, c, 60, 110, 0, 1920).unwrap();
    let before = full_bounce(&mut h, &dir.path().join("keys.wav"), false);
    let res = rpc(&mut h, "mount_plugin", json!({"track":t,"plugin":"reverb"}));
    let after = full_bounce(&mut h, &dir.path().join("reverb.wav"), false);

    assert_eq!(res["slot"], "effect:0");
    assert!(peak(&before) > 0.01 && peak(&after) > 0.01);
    assert!(
        h.project
            .track(t)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap()
            .plugin_id
            .contains("fm-keys")
    );
    rpc(&mut h, "undo", json!({}));
    assert!(h.project.track(t).unwrap().clap_effects.is_empty());
    for input in [
        json!({"track":t,"plugin":"reverb","slot":"instrument"}),
        json!({"track":t,"plugin":"fm-keys","slot":"effect"}),
        json!({"track":t,"plugin":"eq","slot":"bad"}),
        json!({"track":t,"plugin":"eq","effect_index":0}),
        json!({"track":t,"plugin":"eq","effect_index":-1}),
        json!({"track":"master","plugin":"eq","effect_index":19}),
    ] {
        let pre = h.project.to_json_pretty().unwrap();
        assert_eq!(result(&mut h, "mount_plugin", input)["isError"], true);
        assert_eq!(pre, h.project.to_json_pretty().unwrap());
    }
    rpc(&mut h, "mount_plugin", json!({"track":t,"plugin":"eq"}));
    let pre = h.project.to_json_pretty().unwrap();
    let args = |params: Value| json!({"track":t,"slot":"effect","effect_index":0,"params":params});
    let error = result(
        &mut h,
        "set_plugin_params",
        args(json!({"High Gain":-2,"gain":-3})),
    );
    assert_eq!(error["isError"], true);
    let text = error.to_string();
    assert!(
        text.contains("Low Gain") && text.contains("High Gain"),
        "{text}"
    );
    assert_eq!(pre, h.project.to_json_pretty().unwrap());
    assert_eq!(
        result(&mut h, "set_plugin_params", args(json!({" ":3})))["isError"],
        true
    );
    rpc(&mut h, "set_plugin_params", args(json!({"High Gain":-2})));
}
#[test]
fn bounce_only_omits_takes_with_explicit_partial_consent() {
    let d = tempfile::tempdir().unwrap();
    let mut h = empty();
    let t = h.project.add_track("Vox").unwrap();
    let a = d.path().join("A.wav");
    let b = d.path().join("B.wav");
    let tone = sine(440., 24000, 48000.);
    write_test_stereo_wav(&a, 48000, &tone, &tone);
    let tone = sine(660., 24000, 48000.);
    write_test_stereo_wav(&b, 48000, &tone, &tone);
    h.project
        .add_audio_clip(t, "Verse A", a.to_string_lossy(), 0, 960)
        .unwrap();
    h.project
        .add_audio_clip(t, "Verse B", b.to_string_lossy(), 960, 960)
        .unwrap();
    let healthy = d.path().join("healthy.wav");
    let pre = full_bounce(&mut h, &healthy, true);
    std::fs::rename(&b, d.path().join("renamed.wav")).unwrap();
    let partial = d.path().join("partial.wav");
    assert_eq!(pre["partial"], false);
    let mut args = json!({"output_path":partial,"range":"song","tail_secs":0,"format":"float32","analyze_tracks":true});
    let strict = result(&mut h, "bounce_and_analyze", args.clone());
    assert_eq!(strict["isError"], true);
    let msg = strict.to_string();
    assert!(msg.contains("B.wav") && msg.contains("Verse B"));
    assert!(!partial.exists());
    args["allow_missing_media"] = json!(true);
    let report = rpc(&mut h, "bounce_and_analyze", args);
    assert_eq!(report["partial"], true);
    assert_eq!(report["omissions"].as_array().unwrap().len(), 1);
    assert_eq!(report["omissions"][0]["clips"][0]["name"], "Verse B");
    assert_eq!(
        (
            report["stem_coverage"]["measured"].as_u64(),
            report["stem_coverage"]["failed"].as_u64()
        ),
        (Some(0), Some(1))
    );
    assert!(
        report["diagnostics"]
            .to_string()
            .contains("Incomplete bounce")
    );
    let good = daw_engine::decode_audio_file(&healthy).unwrap();
    let bad = daw_engine::decode_audio_file(&partial).unwrap();
    let second = h.project.tempo_map().tick_to_sample(960, 48000) as usize;
    let amplitude = |audio: &daw_core::DecodedAudio, base: usize| {
        sample_peak(&audio.left_slice()[base + 1000..base + 4000])
    };
    assert!(amplitude(&good, second) > 0.02 && amplitude(&bad, 0) > 0.02);
    assert_eq!(amplitude(&bad, second), 0.0);
}
#[test]
fn every_stereo_image_reports_audible_mid_band_for_master_and_stem() {
    let d = tempfile::tempdir().unwrap();
    let signal = sine(1000., 24000, 48000.);
    for (n, right) in [
        signal.clone(),
        signal.iter().map(|v| -v).collect(),
        vec![0.; signal.len()],
    ]
    .into_iter()
    .enumerate()
    {
        let mut h = empty();
        let t = h.project.add_track("Stereo pad").unwrap();
        let src = d.path().join(format!("src{n}.wav"));
        write_test_stereo_wav(&src, 48000, &signal, &right);
        h.project
            .add_audio_clip(t, "Pad", src.to_string_lossy(), 0, 960)
            .unwrap();
        let report = full_bounce(&mut h, &d.path().join(format!("mix{n}.wav")), true);
        for spectrum in [
            &report["mix"]["spectral_balance"],
            &report["tracks"][0]["spectral_balance"],
        ] {
            assert!(
                spectrum["mid_500_2k_hz_pct"].as_f64().unwrap() > 99.,
                "{spectrum}"
            );
        }
    }
}
#[test]
fn raising_silent_prefader_tap_keeps_independent_cue() {
    let mut h = empty();
    let t = h.project.add_track("Lead").unwrap();
    let r = h.project.add_return_track("Cue").unwrap();
    let zero = rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"sends":[{"return":r,"level":0.0,"pre_fader":true}]}),
    );
    let n = h.project.track(t).unwrap().sends.len();
    rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"sends":[{"return":r,"level":0.8}]}),
    );
    let feed = h.project.track(t).unwrap().sends[0];
    assert_eq!(zero["sends"][0]["pre_fader"], true);
    assert_eq!(n, 1);
    assert!(feed.pre_fader);
    let d = tempfile::tempdir().unwrap();
    let c = h.project.add_clip(t, "Notes", 0, 3840).unwrap();
    h.project.add_note(t, c, 60, 100, 0, 1920).unwrap();
    rpc(&mut h, "set_track_mix", json!({"track":t,"volume":0.0}));
    let post = full_bounce(&mut h, &d.path().join("post.wav"), false);
    rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"sends":[{"return":r,"level":0.8,"pre_fader":true}]}),
    );
    let pre = full_bounce(&mut h, &d.path().join("pre.wav"), false);
    assert_eq!(post["mix"]["peak_amplitude"], pre["mix"]["peak_amplitude"]);
    assert!(pre["mix"]["peak_amplitude"].as_f64().unwrap() > 0.01);
}
#[test]
fn send_aliases_require_one_unambiguous_destination_and_mix_setting() {
    let mut host = empty();
    let source = host.project.add_track("Ribbon keys").unwrap();
    let left = host.project.add_return_track("Linen room").unwrap();
    let right = host.project.add_return_track("Copper room").unwrap();
    let before = host.project.clone();
    for (sends, expected) in [
        (
            json!([{"return":"Linen room","return_id":right,"level":0.8}]),
            "different tracks",
        ),
        (
            json!([{"return":"Linen room","level":0.2},{"return_id":left,"level":0.8}]),
            "conflicting send settings",
        ),
        (
            json!([{"return":left,"level":0.4,"pre_fader":true},{"return":"Linen room","level":0.4},{"return_id":left,"level":0.4,"pre_fader":false}]),
            "conflicting send settings",
        ),
        (
            json!([{"return":"Linen room","return_id":9999,"level":0.8}]),
            "not found",
        ),
    ] {
        let args = json!({"track":source,"sends":sends});
        let direct = result(&mut host, "set_track_mix", args.clone());
        assert_eq!(direct["isError"], true, "{direct}");
        assert!(
            direct["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{direct}"
        );
        for dry in [false, true] {
            let batch = result(
                &mut host,
                "batch",
                json!({"dry_run":dry,"actions":[
                {"tool":"set_track_mix","args":{"track":source,"name":"Unwanted rename"}},
                {"tool":"set_track_mix","args":args}]}),
            );
            assert_eq!(batch["isError"], true, "{batch}");
            assert!(
                batch["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{batch}"
            );
            assert!(host.batch_preview().is_none());
        }
        assert_eq!(host.project, before);
        assert_eq!(host.edits.undo_len(), 0);
    }
    let ok = rpc(
        &mut host,
        "set_track_mix",
        json!({"track":source,"sends":[
            {"return":"Linen room","return_id":left,"level":0.4,"pre_fader":true},
            {"return_id":left,"level":0.4},
            {"return_id":right,"level":0.6}
        ]}),
    );
    assert_eq!(ok["sends"].as_array().unwrap().len(), 2);
    let sends = &host.project.track(source).unwrap().sends;
    assert!(
        sends
            .iter()
            .any(|s| s.return_id == left && s.pre_fader && s.level == 0.4)
    );
    assert!(
        sends
            .iter()
            .any(|s| s.return_id == right && !s.pre_fader && s.level == 0.6)
    );
    rpc(&mut host, "undo", json!({}));
    assert!(host.project.track(source).unwrap().sends.is_empty());
}

#[test]
fn clear_sends_with_active_automation() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Dry to headphones").unwrap();
    let r = h.project.add_return_track("Wet to master").unwrap();
    let c = h.project.add_clip(t, "Test phrase", 0, 3840).unwrap();
    h.project.add_note(t, c, 60, 100, 0, 1920).unwrap();
    assert!(h.project.set_hardware_output(t, Some(1))); // no dry signal on master
    rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"sends":[{"return":r,"level":0.6}]}),
    );
    let mut lane = daw_core::AutomationLane {
        enabled: true,
        ..Default::default()
    };
    lane.insert_point(0, 0.8);
    h.project
        .track_mut(t)
        .unwrap()
        .send_automation
        .push(daw_core::SendLane { return_id: r, lane });
    let tmp = tempfile::tempdir().unwrap();
    let before = bounce(&mut h, &tmp.path().join("before.wav"), "song")["mix"]["peak_amplitude"]
        .as_f64()
        .unwrap();

    let state = h.project.to_json_pretty().unwrap();
    assert_eq!(
        result(
            &mut h,
            "set_track_mix",
            json!({"track":t,"clear_sends":true})
        )["isError"],
        true
    );
    assert_eq!(state, h.project.to_json_pretty().unwrap());
    let rep = rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"clear_sends":true,"disable_automation":true}),
    );
    assert_eq!(rep["sends"], json!([]));
    assert!(!h.project.track(t).unwrap().send_automation[0].lane.enabled);
    assert_eq!(
        peak(&bounce(&mut h, &tmp.path().join("off.wav"), "song")),
        0.
    );
    reopen(&mut h);
    assert_eq!(
        peak(&bounce(&mut h, &tmp.path().join("reopen.wav"), "song")),
        0.
    );
    rpc(&mut h, "undo", json!({}));
    assert!(
        h.project.track(t).unwrap().send_automation[0]
            .lane
            .is_active()
    );
    assert_eq!(
        peak(&bounce(&mut h, &tmp.path().join("undo.wav"), "song")),
        before
    );
}
#[test]
fn mixed_meter_loop_length_and_audio() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.bpm = 120.0;
    h.project.tempo_points.clear();
    h.project.transport.time_signature = daw_core::TimeSignature::default();
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 3840,
        signature: daw_core::TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    }];
    let t = h.project.add_track("Bar 3 only").unwrap();
    let c = h.project.add_clip(t, "Downbeat cue", 0, 10080).unwrap();
    h.project.add_note(t, c, 60, 110, 6900, 480).unwrap();
    let intended = h.project.signature_map().bar_tick(2);
    rpc(
        &mut h,
        "set_tempo_meter_loop",
        json!({"loop_bars":2,"loop_enabled":true}),
    );
    let a_end = h.project.transport.loop_region.end_tick;
    let tmp = tempfile::tempdir().unwrap();
    let a = bounce(&mut h, &tmp.path().join("count.wav"), "loop");
    reopen(&mut h);
    assert_eq!(h.project.transport.loop_region.end_tick, a_end);
    rpc(
        &mut h,
        "set_tempo_meter_loop",
        json!({"loop_start":"1.1.1","loop_end":"3.1.1","loop_enabled":true}),
    );
    let b_end = h.project.transport.loop_region.end_tick;
    let b = bounce(&mut h, &tmp.path().join("position.wav"), "loop");

    assert_eq!((intended, a_end, b_end), (6720, 6720, 6720));
    assert_eq!(a["mix"]["duration_secs"], 3.5);
    assert_eq!(a["mix"], b["mix"]);
    assert_eq!(peak(&a), 0.);
}
#[test]
fn automated_fader_requires_consent_to_override() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Vocals").unwrap();
    let c = h.project.add_clip(t, "Phrase", 0, 3840).unwrap();
    h.project.add_note(t, c, 62, 110, 0, 2400).unwrap();
    let lane = &mut h.project.track_mut(t).unwrap().volume_automation;
    lane.enabled = true;
    lane.insert_point(0, 0.8);
    let tmp = tempfile::tempdir().unwrap();
    let peak = |h: &mut TestHost, filename: &str| {
        bounce(h, &tmp.path().join(filename), "song")["mix"]["peak_amplitude"]
            .as_f64()
            .unwrap()
    };

    let before = peak(&mut h, "before.wav");
    assert!(before > 0.01);
    let res = result(&mut h, "set_track_mix", json!({"track":t,"volume":0.0}));
    assert_eq!(res["isError"], true);
    assert_eq!(peak(&mut h, "unchanged.wav"), before);
    rpc(
        &mut h,
        "set_track_mix",
        json!({"track":t,"volume":0.0,"disable_automation":true}),
    );
    assert_eq!(peak(&mut h, "zero.wav"), 0.);
    reopen(&mut h);
    assert_eq!(peak(&mut h, "reopen.wav"), 0.);
    rpc(&mut h, "undo", json!({}));
    assert_eq!(peak(&mut h, "restored.wav"), before);
}
#[test]
fn mixed_meter_clip_and_note_duration_against_explicit_coordinates() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    h.project.transport.time_signature = daw_core::TimeSignature::default();
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 3840,
        signature: daw_core::TimeSignature {
            numerator: 3,
            denominator: 4,
        },
    }];
    let t = h.project.add_track("Held viola").unwrap();
    let wrote = rpc(
        &mut h,
        "write_midi_notes",
        json!({"track":t,"clip_name":"Two bars","clip_length":"2 bars","notes":[{"pitch":64,"start":0,"duration":"2 bars"}]}),
    );
    let c = wrote["clip_id"].as_u64().unwrap();
    let clip = h.project.clip(t, c).unwrap();
    let duration = clip.notes[0].duration_ticks;
    let length = clip.length_ticks;
    let explicit = h.project.signature_map().bar_tick(2);
    assert_eq!((length, duration, explicit), (6720, 6720, 6720));
}
#[test]
fn hardware_to_master_preview_shows_audible_routing_change() {
    let mut h = TestHost::default();
    h.project.tracks.clear();
    let t = h.project.add_track("Drummer click").unwrap();
    let c = h
        .project
        .add_clip(t, "Click only in phones", 0, 3840)
        .unwrap();
    h.project.add_note(t, c, 79, 115, 0, 1600).unwrap();
    h.project.set_hardware_output(t, Some(1));
    let tmp = tempfile::tempdir().unwrap();
    let old = rpc(&mut h, "get_session_overview", json!({}));
    let first = old["tracks"][0].clone();
    assert_eq!(first["output_bus"], Value::Null);
    assert_eq!(first["hardware_output"], 1);
    assert_eq!(first["output_destination"], "Hardware outputs 3/4");
    let dry = bounce(&mut h, &tmp.path().join("phones.wav"), "song");
    let proposal = rpc(
        &mut h,
        "batch",
        json!({"dry_run":true,"actions":[{"tool":"set_track_mix","args":{"track":t,"output_bus":null}}]}),
    );
    let details = serde_json::to_value(h.preview.as_ref().unwrap().changes()).unwrap();
    assert!(
        details[0]["details"]
            .to_string()
            .contains("Hardware outputs 3/4 → Master"),
        "{details}"
    );
    rpc(
        &mut h,
        "apply_preview",
        json!({"preview_id":proposal["preview_id"]}),
    );
    let new = rpc(&mut h, "get_session_overview", json!({}));
    assert_eq!(new["tracks"][0]["output_destination"], "Master");
    let wet = bounce(&mut h, &tmp.path().join("master.wav"), "song");
    assert_eq!(dry["mix"]["peak_amplitude"], 0.0);
    assert!(wet["mix"]["peak_amplitude"].as_f64().unwrap() > 0.01);
    assert!(h.project.track(t).unwrap().hardware_output.is_none());
    rpc(&mut h, "undo", json!({}));
    assert_eq!(h.project.track(t).unwrap().hardware_output, Some(1));
}

#[test]
fn missing_drum_rack_sample_is_not_reported_as_a_complete_bounce() {
    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("Hat.wav");
    let wave = sine(1000., 4800, 48000.);
    write_test_stereo_wav(&sample, 48000, &wave, &wave);
    let mut h = empty();
    let t = rpc(
        &mut h,
        "create_track",
        json!({"name":"Hats","plugin":"drum-rack"}),
    )["track_id"]
        .as_u64()
        .unwrap();
    rpc(
        &mut h,
        "load_drum_rack_pad",
        json!({"track":t,"pad":"snare","sample_path":sample}),
    );
    rpc(
        &mut h,
        "upsert_drum_pattern",
        json!({"track":t,"lanes":{"snare":"x..."}}),
    );
    std::fs::rename(&sample, dir.path().join("moved.wav")).unwrap();
    let output = dir.path().join("render.wav");
    let mut args = json!({"output_path":output,"range":"song","tail_secs":0,"analyze_tracks":true});
    let missing = result(&mut h, "bounce_and_analyze", args.clone());
    assert_eq!(missing["isError"], true);
    assert!(!output.exists());
    args["allow_missing_media"] = json!(true);
    let report = rpc(&mut h, "bounce_and_analyze", args);
    assert_eq!(report["partial"], true);
    let omitted = &report["omissions"][0];
    assert_eq!(omitted["kind"], "plugin");
    assert_eq!(omitted["track_id"], t);
    assert!(
        omitted["reason"].as_str().unwrap().contains("Hat.wav"),
        "{omitted}"
    );
    assert_eq!(report["stem_coverage"]["failed"], 1);
}

#[test]
fn loop_quantize_keeps_audible_hits_in_the_partial_final_repeat_after_a_time_scale() {
    let mut h = empty();
    let t = h.project.add_track("Swung toms").unwrap();
    let c = h.project.add_clip(t, "Partial loop", 0, 3840).unwrap();
    let late = h.project.add_note(t, c, 48, 90, 900, 36).unwrap();
    assert!(h.project.set_clip_looped(t, c, true));
    assert_eq!(h.project.scale_notes_time(t, c, &[late], 2, 1), 1);
    {
        let clip = h.project.clip_mut(t, c).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(3840);
        clip.length_ticks = 5720;
    }
    let heard = |h: &TestHost| {
        h.project
            .clip(t, c)
            .unwrap()
            .effective_note_occurrences()
            .into_iter()
            .map(|(_, a, b)| (a, b))
            .collect::<Vec<_>>()
    };
    let before = heard(&h);
    assert_eq!(before, [(1800, 1872), (5640, 5712)]);
    rpc(
        &mut h,
        "quantize_notes",
        json!({"track":t,"clip":c,"grid":"1/4"}),
    );
    assert_eq!(heard(&h), before);
}

#[test]
fn swing_quantization_restarts_at_odd_meter_barlines() {
    let mut h = empty();
    h.project.transport.time_signature = daw_core::TimeSignature {
        numerator: 7,
        denominator: 8,
    };
    let t = h.project.add_track("Odd-meter melody").unwrap();
    let c = h.project.add_clip(t, "Played keys", 0, 6720).unwrap();
    for bar in 0..2 {
        for step in 0..7 {
            h.project
                .add_note(t, c, 60 + step as u8, 80, bar * 3360 + step * 480 + 16, 140)
                .unwrap();
        }
    }
    let before = h.project.clone();
    let q = rpc(
        &mut h,
        "batch",
        json!({"dry_run":true,"label":"Odd-meter swing","actions":[{"tool":"quantize_notes","args":{"track":t,"clip":c,"grid":"1/8","swing":1.0}}]}),
    );
    assert_eq!(h.project, before);
    rpc(
        &mut h,
        "apply_preview",
        json!({"preview_id":q["preview_id"]}),
    );
    let starts = h
        .project
        .clip(t, c)
        .unwrap()
        .notes
        .iter()
        .map(|n| n.start_tick)
        .collect::<Vec<_>>();
    assert_eq!(
        starts,
        [
            0, 640, 960, 1600, 1920, 2560, 2880, 3360, 4000, 4320, 4960, 5280, 5920, 6240
        ]
    );
    assert!(
        h.project
            .clip(t, c)
            .unwrap()
            .notes
            .iter()
            .all(|n| n.duration_ticks == 140 && n.velocity == 80)
    );
    rpc(&mut h, "undo", json!({}));
    assert_eq!(h.project, before);
}

#[test]
fn quantize_bar_and_beat_follow_meter_boundaries_even_with_swing_argument() {
    let mut h = empty();
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 4100,
        signature: daw_core::TimeSignature {
            numerator: 5,
            denominator: 8,
        },
    }];
    let bar_track = h.project.add_track("Barline accents").unwrap();
    let beat_track = h.project.add_track("Beat attacks").unwrap();
    let bar_clip = h
        .project
        .add_clip(bar_track, "Bar stabs", 0, 11300)
        .unwrap();
    let beat_clip = h.project.add_clip(beat_track, "Keys", 0, 11300).unwrap();
    let bars = [4100, 6500, 8900];
    let mut beats = Vec::new();
    for &bar in &bars {
        h.project
            .add_note(bar_track, bar_clip, 60, 80, bar + 36, 230)
            .unwrap();
        for i in 0..5 {
            let tick = bar + i * 480;
            beats.push(tick);
            h.project
                .add_note(beat_track, beat_clip, 64, 76, tick + 23, 132)
                .unwrap();
        }
    }
    let before = h.project.clone();
    let q = rpc(
        &mut h,
        "batch",
        json!({"dry_run":true,"label":"Align to meter","actions":[
            {"tool":"quantize_notes","args":{"track":bar_track,"clip":bar_clip,"grid":"bar","swing":0.8}},
            {"tool":"quantize_notes","args":{"track":beat_track,"clip":beat_clip,"grid":"beat","swing":0.8}}
        ]}),
    );
    assert_eq!(h.project, before);
    rpc(
        &mut h,
        "apply_preview",
        json!({"preview_id":q["preview_id"]}),
    );
    let starts = |track, clip| {
        h.project
            .clip(track, clip)
            .unwrap()
            .notes
            .iter()
            .map(|n| n.start_tick)
            .collect::<Vec<_>>()
    };
    assert_eq!(starts(bar_track, bar_clip), bars);
    assert_eq!(starts(beat_track, beat_clip), beats);
    rpc(&mut h, "undo", json!({}));
    assert_eq!(h.project, before);
}

#[test]
fn quantize_swing_preserves_fixed_and_triplet_controls_after_a_partial_bar() {
    let mut h = empty();
    h.project.signature_points = vec![daw_core::SignaturePoint {
        tick: 4100,
        signature: daw_core::TimeSignature {
            numerator: 5,
            denominator: 8,
        },
    }];
    let t = h.project.add_track("Grid controls").unwrap();
    let c = h.project.add_clip(t, "Notes", 4100, 2400).unwrap();
    let eighth = h.project.add_note(t, c, 60, 80, 30, 60).unwrap();
    let thirtysecond = h.project.add_note(t, c, 62, 80, 130, 60).unwrap();
    let triplet = h.project.add_note(t, c, 64, 80, 335, 60).unwrap();
    let fixed = h.project.add_note(t, c, 65, 80, 790, 60).unwrap();
    let straight = h.project.add_note(t, c, 67, 80, 495, 60).unwrap();
    // Test the exact absolute 1/4 behavior, as well as the fractional grid
    // restart, existing triplet behavior and zero-swing path.
    for (id, grid, swing, expected, effective) in [
        (eighth, "1/8", 1.0, 0, 1.0),
        (thirtysecond, "1/32", 1.0, 160, 1.0),
        (triplet, "1/8t", 1.0, 320, 0.0),
        (fixed, "1/4", 0.0, 700, 0.0),
        (straight, "1/8", 0.0, 480, 0.0),
    ] {
        let r = rpc(
            &mut h,
            "quantize_notes",
            json!({"track":t,"clip":c,"grid":grid,"swing":swing,"note_ids":[id]}),
        );
        assert_eq!(r["effective_swing"], effective);
        let n = h
            .project
            .clip(t, c)
            .unwrap()
            .notes
            .iter()
            .find(|n| n.id == id)
            .unwrap();
        assert_eq!(n.start_tick, expected, "{grid}");
        assert_eq!(n.duration_ticks, 60);
    }
}

#[test]
fn auto_tail_follows_the_audible_delay_automation_at_the_end_of_a_bounce() {
    let mut h = empty();
    let dir = tempfile::tempdir().unwrap();
    rpc(
        &mut h,
        "set_tempo_meter_loop",
        json!({
            "bpm":120,"loop_start":"1.1.1","loop_end":"2.1.1","loop_enabled":true
        }),
    );
    rpc(
        &mut h,
        "create_track",
        json!({
            "name":"Drops","synth_patch":{"waveform":"sine","attack_secs":0.001,"release_secs":0.01}
        }),
    );
    rpc(
        &mut h,
        "write_midi_notes",
        json!({
            "track":"Drops","clip_name":"Echo at the seam","clip_length":"1 bar",
            "notes":[{"start":"3749t","duration":"57t","pitch":76,"velocity":97}]
        }),
    );
    rpc(
        &mut h,
        "mount_plugin",
        json!({
            "track":"Drops","slot":"effect","plugin":"org.overdaw.delay",
            "params":{"Time":400,"Feedback":0,"Mix":0,"Sync":0}
        }),
    );

    let render = |h: &mut TestHost, name: &str, auto: bool, tail: f32| {
        let path = dir.path().join(name);
        rpc(
            h,
            "bounce_and_analyze",
            json!({
                "output_path":path,"range":"loop","format":"float32","sample_rate":48000,
                "tail_secs":tail,"auto_plugin_tail":auto,"analyze_tracks":false,"musical_review":false
            }),
        );
        daw_engine::decode_audio_file(&path)
            .unwrap()
            .left_slice()
            .to_vec()
    };
    let frames = 96_000;
    // The unautomated dry delay is truly tail-free, not a reason to add arbitrary silence.
    assert_eq!(render(&mut h, "dry.wav", true, 0.).len(), frames);
    rpc(
        &mut h,
        "edit_automation",
        json!({
            "track":"Drops","slot":"effect","effect_index":0,"lane":"parameter","param_id":4,
            "enabled":true,"replace":true,"value_unit":"normalized",
            "points":[{"position":"0t","value":0},{"position":"3500t","value":0},{"position":"3600t","value":1}]
        }),
    );
    let manual = render(&mut h, "manual.wav", false, 0.7);
    let automatic = render(&mut h, "automatic.wav", true, 0.);
    let last = manual.iter().rposition(|s| s.abs() > 0.001).unwrap();
    assert!(
        last > frames + 16_000,
        "manual tail never reached the delayed drop"
    );
    assert!(
        automatic.len() > last,
        "auto-tail truncated the audible drop at {last}"
    );
    let max_error = automatic[..=last]
        .iter()
        .zip(&manual[..=last])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert_eq!(
        max_error, 0.0,
        "auto and manual exports must null through the audible echo"
    );
}
