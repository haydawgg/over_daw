use super::*;

#[test]
fn meters_and_faders_share_one_db_scale() {
    for db in [-48.0_f32, -24.0, -12.0, -6.0, 0.0, 3.0] {
        assert!((level_position(db) - gain_to_fader(db_to_gain(db))).abs() < 1e-6);
    }
    assert_eq!(level_position(MIN_DB), 0.0);
    assert_eq!(level_position(MAX_DB), 1.0);
    assert_eq!(gain_to_fader(fader_to_gain(1.0)), 1.0);
    assert_eq!(level_position(MAX_DB + 6.0), 1.0);
    // Zones climb in order and the last one reaches the top of the scale.
    let tops: Vec<f32> = METER_ZONES
        .iter()
        .map(|(db, _)| level_position(*db))
        .collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]));
    assert!((tops[2] - 1.0).abs() < 1e-6);
}

#[test]
fn strip_names_drop_only_the_shared_builtin_prefix() {
    assert_eq!(strip_plugin_name("OverDAW Reverb"), "Reverb");
    assert_eq!(strip_plugin_name("OverDAW EQ +2"), "EQ +2");
    assert_eq!(strip_plugin_name("Surge XT"), "Surge XT");
    // Never strip a name down to nothing.
    assert_eq!(strip_plugin_name("OverDAW "), "OverDAW ");
}

#[test]
fn hardware_output_choices_cover_device_pairs_and_keep_missing_routes_visible() {
    assert_eq!(hardware_output_choices(1, None), vec![0]);
    assert_eq!(hardware_output_choices(4, None), vec![0, 1, 2, 3]);
    assert_eq!(
        hardware_output_choices(2, Some(5)),
        vec![0, 1, 5],
        "a saved route beyond the active device stays selectable/visible"
    );
    assert_eq!(
        hardware_output_choices(99, None).len(),
        daw_core::MAX_OUTPUT_PAIRS
    );
    assert_eq!(hardware_output_label(0), "Out 1/2");
    assert_eq!(hardware_output_label(7), "Out 15/16");
}

#[test]
fn mixer_output_menu_routes_a_track_to_a_hardware_pair() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = crate::empty_project();
    let track_id = project.tracks[0].id;
    let mut selected = Some(track_id);
    let mut mixer = MixerView {
        available_output_pairs: 4,
        ..Default::default()
    };
    let mut frame = |events| {
        let mut changes = MixerOutput::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 1400.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                changes = mixer.ui(
                    ui,
                    &mut project,
                    &mut selected,
                    false,
                    &[],
                    &mut crate::sample_browser::SampleBrowser::default(),
                    &[],
                    &[],
                );
            },
        );
        output.textures_delta.clear();
        (output, changes)
    };
    let center_of = |output: &egui::FullOutput, label: &str| {
        output
            .platform_output
            .accesskit_update
            .as_ref()?
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label) && node.bounds().is_some())
            .and_then(|(_, node)| node.bounds())
            .map(|rect| {
                egui::pos2(
                    ((rect.x0 + rect.x1) / 2.0) as f32,
                    ((rect.y0 + rect.y1) / 2.0) as f32,
                )
            })
    };
    let click = |pos: egui::Pos2, pressed: bool| {
        vec![egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }]
    };
    let (output, _) = frame(vec![]);
    let button = center_of(&output, "Output: Master").expect("output dropdown");
    frame(vec![egui::Event::PointerMoved(button)]);
    frame(click(button, true));
    frame(vec![egui::Event::PointerMoved(button)]);
    frame(click(button, false));
    let (output, _) = frame(vec![]);
    let choice = center_of(&output, "Out 3/4").expect("hardware output pair in the open menu");
    frame(vec![egui::Event::PointerMoved(choice)]);
    frame(click(choice, true));
    frame(vec![egui::Event::PointerMoved(choice)]);
    let (output, result) = frame(click(choice, false));
    let (_, result) = if result.commands.is_empty() {
        let (_, after) = frame(vec![]);
        (output, after)
    } else {
        (output, result)
    };
    let track = project.track(track_id).unwrap();
    assert_eq!(track.hardware_output, Some(1));
    assert_eq!(track.output_bus, None);
    assert!(result.commands.iter().any(|cmd| matches!(
        cmd,
        Command::SetTrackRouting {
            track_id: id,
            hardware_output: Some(1),
            ..
        } if *id == track_id
    )));
}

#[test]
fn fader_taper_round_trips_and_puts_unity_high_on_the_throw() {
    for gain in [0.05_f32, 0.25, 0.5, 1.0, 1.4] {
        let back = fader_to_gain(gain_to_fader(gain));
        assert!((back - gain).abs() < 1e-3, "{gain} -> {back}");
    }
    let unity = gain_to_fader(1.0);
    assert!((0.74..0.8).contains(&unity), "{unity}");
    assert_eq!(fader_to_gain(0.0), 0.0);
    assert!((gain_to_db(fader_to_gain(1.0)) - MAX_DB).abs() < 1e-3);
    // Half the travel is no longer near-silence: the midpoint is about -12 dB.
    let mid = gain_to_db(fader_to_gain(0.5));
    assert!((-14.0..-10.0).contains(&mid), "{mid}");
}

#[test]
fn double_click_track_fader_sets_unity_and_sends_volume() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = crate::empty_project();
    let track_id = project.tracks[0].id;
    let mut selected = Some(track_id);
    let mut mixer = MixerView::default();
    let mut frame = |events| {
        let mut changes = MixerOutput::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 680.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                changes = mixer.ui(
                    ui,
                    &mut project,
                    &mut selected,
                    false,
                    &[],
                    &mut crate::sample_browser::SampleBrowser::default(),
                    &[],
                    &[],
                );
            },
        );
        output.textures_delta.clear();
        (output, changes)
    };
    let nodes = frame(vec![])
        .0
        .platform_output
        .accesskit_update
        .unwrap()
        .nodes;
    let bounds = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::Role::Slider)
        .filter_map(|(_, node)| node.bounds())
        .filter(|r| r.height() > r.width())
        .min_by(|a, b| a.x0.total_cmp(&b.x0))
        .unwrap();
    let pos = egui::pos2(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    );
    frame(vec![egui::Event::PointerMoved(pos)]);
    let click = |pressed| {
        vec![egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }]
    };
    frame(click(true));
    frame(click(false));
    frame(click(true));
    let (_, result) = frame(click(false));
    assert!(
        result.commands.iter().any(|cmd| matches!(cmd,
            Command::SetTrackVolume { track_id: id, volume } if *id == track_id && *volume == 1.0))
    );
    assert_eq!(project.tracks[0].volume, 1.0);
}

#[test]
fn typed_levels_and_pan_parse() {
    assert_eq!(parse_db("-6 dB"), Some(-6.0));
    assert_eq!(parse_db("+1.5"), Some(1.5));
    assert_eq!(parse_db("-inf"), Some(f64::from(MIN_DB)));
    assert_eq!(parse_db(&format_db(0.0)), Some(f64::from(MIN_DB)));
    assert_eq!(db_to_gain(MIN_DB), 0.0);
    assert_eq!(gain_to_db(0.0), MIN_DB);
    assert_eq!(parse_pan("L40"), Some(-40.0));
    assert_eq!(parse_pan("r 25"), Some(25.0));
    assert_eq!(parse_pan("C"), Some(0.0));
    assert_eq!(parse_pan("-10"), Some(-10.0));
    assert_eq!(parse_pan("x"), None);
}

#[test]
fn cross_track_fx_move_refuses_full_destination_without_losing_source() {
    // Regression test (audit #11 / test #4): capacity is verified
    // before the source insert is removed.
    let mut app = crate::DawApp::new();
    let src = app.project.tracks[0].id;
    let dst = app.project.add_track("Dest").unwrap();
    app.project
        .track_mut(src)
        .unwrap()
        .clap_effects
        .push(daw_core::ClapPluginConfig::default());
    for _ in 0..daw_core::MAX_TRACK_EFFECTS {
        app.project
            .track_mut(dst)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig::default());
    }
    assert!(!app.apply_fx_drop(src, 0, dst, 0, false));
    assert_eq!(
        app.project.track(src).unwrap().clap_effects.len(),
        1,
        "source insert must survive a refused move"
    );
    assert_eq!(
        app.project.track(dst).unwrap().clap_effects.len(),
        daw_core::MAX_TRACK_EFFECTS
    );
    // And a move with room still works.
    app.project.track_mut(dst).unwrap().clap_effects.pop();
    assert!(app.apply_fx_drop(src, 0, dst, 0, false));
    assert_eq!(app.project.track(src).unwrap().clap_effects.len(), 0);
    assert_eq!(
        app.project.track(dst).unwrap().clap_effects.len(),
        daw_core::MAX_TRACK_EFFECTS
    );
}

#[test]
fn frozen_track_insert_bypass_clicks_do_nothing() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    ctx.enable_accesskit();
    let mut project = crate::empty_project();
    let track_id = project.tracks[0].id;
    let clip = project
        .add_audio_clip(track_id, "Src", "s.wav", 0, 1_920)
        .unwrap();
    let frozen_src = project.audio_clip(track_id, clip).unwrap().clone();
    let track = project.track_mut(track_id).unwrap();
    track.frozen = Some(frozen_src);
    track.clap_effects = vec![daw_core::ClapPluginConfig {
        plugin_id: "test.fx".to_owned(),
        ..Default::default()
    }];
    let mut selected = Some(track_id);
    let mut mixer = MixerView::default();
    let mut frame = |events| {
        let mut changes = MixerOutput::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 680.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                changes = mixer.ui(
                    ui,
                    &mut project,
                    &mut selected,
                    false,
                    &[],
                    &mut crate::sample_browser::SampleBrowser::default(),
                    &[],
                    &[],
                );
            },
        );
        output.textures_delta.clear();
        (output, changes)
    };
    let nodes = frame(vec![])
        .0
        .platform_output
        .accesskit_update
        .unwrap()
        .nodes;
    let buttons: Vec<egui::Pos2> = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::Role::Button)
        .filter_map(|(_, node)| node.bounds())
        .map(|r| egui::pos2(((r.x0 + r.x1) / 2.0) as f32, ((r.y0 + r.y1) / 2.0) as f32))
        .collect();
    assert!(!buttons.is_empty());
    for pos in buttons {
        frame(vec![egui::Event::PointerMoved(pos)]);
        let click = |pressed| {
            vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        frame(click(true));
        let (_, out) = frame(click(false));
        assert!(
            !out.effects_changed
                && out.fx_remove_request.is_none()
                && out.fx_drop_request.is_none(),
            "frozen rack must not emit insert edits"
        );
    }
    assert!(
        !project.tracks[0].clap_effects[0].bypassed,
        "frozen insert bypass stays unchanged"
    );
}

#[test]
fn strips_share_spare_width_up_to_a_limit() {
    let size = StripSize::default();
    let base = size.width(false);
    assert_eq!(
        size.fitted(false, 400., 12, 0.),
        base,
        "crowded: scroll instead"
    );
    assert_eq!(size.fitted(false, 9000., 4, 0.), base * 1.6);
    let compact = StripSize::Compact;
    assert_eq!(compact.fitted(false, 9000., 4, 0.), compact.width(false));
}

#[test]
fn the_channel_panel_only_takes_width_the_strips_cannot_use() {
    let size = StripSize::default();
    let widest = (size.width(false) * 1.6 + 26.) * 4.;
    let panel = |room| channel_panel(size, false, room, 4, 0.);
    assert_eq!(
        panel(widest + 200.),
        None,
        "strips still growing or little left"
    );
    let width = panel(widest + 400.).unwrap();
    assert!((387. ..=388.).contains(&width), "{width}");
    assert_eq!(panel(widest + 2000.), Some(480.));
    // The strips keep the width they had without the panel.
    let room = widest + 400.;
    assert_eq!(
        size.fitted(false, room, 4, 0.),
        size.fitted(false, room - width, 4, 0.)
    );
    assert_eq!(channel_panel(size, true, room, 4, 0.), None, "small window");
}
