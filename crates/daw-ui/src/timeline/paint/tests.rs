use super::*;

fn rect(x: f32, y: f32, width: f32, height: f32) -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, height))
}

#[test]
fn loop_part_culling_matches_a_full_scan_in_pixel_space() {
    let cap = daw_core::MAX_LOOP_ITERATIONS_PER_CLIP;
    for (clip, length, cycle) in [
        (rect(10., 0., 10., 50.), 11, 3),
        (rect(-100_000., 0., 210_000., 50.), 8_593, 37),
        (rect(-1_200., 0., 3_000., 50.), 13_973, 3),
        (rect(-134_217_728., 0., 134_226_000., 50.), 4_000, 3),
        (rect(-180., 0., 400., 50.), u64::MAX, u64::MAX / 4),
    ] {
        for viewport in [
            rect(-2_000., 0., 4_000., 50.),
            rect(0., 15., 107.5, 35.),
            rect(349., -10., 100., 30.),
            rect(850., 70., 100., 30.),
            rect(500_000., 0., 50., 50.),
        ] {
            let expected = |start: u64, limit: u64, span: u64| {
                if viewport.top() - LOOP_PAINT_PAD > clip.bottom() {
                    return Vec::new();
                }
                (start..length.div_ceil(cycle).min(limit))
                    .filter(|&i| {
                        preview_tick_x(clip, length, i * cycle) <= viewport.right() + LOOP_PAINT_PAD
                            && preview_tick_x(
                                clip,
                                length,
                                (i + span).saturating_mul(cycle).min(length),
                            ) >= viewport.left() - LOOP_PAINT_PAD
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                visible_loop_parts(clip, viewport, length, cycle, LoopPaint::Segment)
                    .collect::<Vec<_>>(),
                expected(0, cap, 1)
            );
            assert_eq!(
                visible_loop_parts(clip, viewport, length, cycle, LoopPaint::Divider)
                    .collect::<Vec<_>>(),
                expected(1, cap + 1, 0)
            );
        }
    }
}

fn line_shapes(
    clip: &daw_core::Clip,
    preview: egui::Rect,
    viewport: egui::Rect,
) -> Vec<([egui::Pos2; 2], egui::Stroke)> {
    let ctx = egui::Context::default();
    let mut frame = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(preview.expand(10.0)),
            ..Default::default()
        },
        |ui| {
            let painter = ui
                .ctx()
                .layer_painter(egui::LayerId::background())
                .with_clip_rect(viewport);
            draw_midi_preview(&painter, preview, clip, theme::palette::text());
            paint_loop_dividers(
                &painter,
                preview,
                clip.length_ticks,
                clip.loop_cycle_ticks(),
            );
        },
    );
    // Headless geometry tests have no renderer to upload font textures.
    frame.textures_delta.clear();
    frame
        .shapes
        .into_iter()
        .filter_map(|shape| match shape.shape {
            egui::Shape::LineSegment { points, stroke } => Some((points, stroke)),
            _ => None,
        })
        .collect()
}

#[test]
fn loop_preview_culls_hidden_strokes_without_changing_visible_notes_or_dividers() {
    let mut project = crate::empty_project();
    let track = project.tracks[0].id;
    let id = project.add_clip(track, "Loop", 0, 960).unwrap();
    // One brief note, one that crosses a cycle boundary. The pitch range
    // remains stable even when the longest or highest note is not visible.
    for (pitch, start, duration) in [(60, 5, 1), (72, 840, 120), (52, 130, 70)] {
        project
            .add_note(track, id, pitch, 88, start, duration)
            .unwrap();
    }
    let clip = project.clip_mut(track, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    clip.length_ticks = 500 * 960 + 150;
    let preview = rect(15.125, 12., 50_000.75, 42.);
    let whole = line_shapes(clip, preview, preview);
    let boundary = preview_tick_x(preview, clip.length_ticks, 500 * 960);
    let viewport = rect(boundary - 1.5, 27., 37., 31.);
    let narrow = line_shapes(clip, preview, viewport);
    assert!(whole.len() > 1_500);
    assert!(narrow.len() < 48, "paint the final slice, not every loop");
    let visible = |lines: Vec<([egui::Pos2; 2], egui::Stroke)>| {
        lines
            .into_iter()
            .filter(|(pos, _)| {
                egui::Rect::from_two_pos(pos[0], pos[1])
                    .expand(2.)
                    .intersects(viewport.intersect(preview))
            })
            .collect::<Vec<_>>()
    };
    let before = visible(whole);
    assert!(before.len() >= 2);
    assert_eq!(before, visible(narrow));
}

#[test]
fn loop_preview_skips_a_fully_hidden_lane() {
    let mut project = crate::empty_project();
    let track = project.tracks[0].id;
    let id = project.add_clip(track, "Loop", 0, 960).unwrap();
    project.add_note(track, id, 60, 100, 0, 120).unwrap();
    let clip = project.clip_mut(track, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    clip.length_ticks = 120 * 960;
    let preview = rect(12., 40., 5_000., 42.);
    assert!(line_shapes(clip, preview, rect(12., 0., 1_000., 20.)).is_empty());
}

#[test]
fn offscreen_audio_loops_keep_the_same_visible_partial_waveform() {
    let mut project = crate::empty_project();
    let track = project.tracks[0].id;
    let id = project
        .add_audio_clip(track, "Loop", "fixture.wav", 0, 960)
        .unwrap();
    let clip = project.audio_clip_mut(track, id).unwrap();
    clip.looped = true;
    clip.loop_length_ticks = Some(960);
    clip.length_ticks = 96 * 960 + 200;
    clip.source_window_secs = Some(0.4);
    clip.offset_secs = 0.1;
    let tempo = daw_core::TempoMap::constant(120.0);
    let peaks = (0..512)
        .map(|i| {
            let signal = (i as f32 * 0.093).sin() * 0.8;
            (-signal.abs(), signal.abs())
        })
        .collect();
    let audio =
        daw_core::DecodedAudio::from_channels(1_000, vec![0.; 1_000], vec![0.; 1_000], peaks);
    let area = rect(12.125, 10., 96_000.25, 42.);
    let viewport = rect(area.right() - 900.75, 10., 1_000., 42.);
    let draw = |viewport_culled| {
        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(area.expand(100.)),
                ..Default::default()
            },
            |ui| {
                let painter = ui
                    .ctx()
                    .layer_painter(egui::LayerId::background())
                    .with_clip_rect(viewport);
                let color = theme::palette::text();
                if viewport_culled {
                    draw_arranged_waveform(&painter, area, &audio, clip, &tempo, color);
                } else {
                    // The previous loop calls the same real peak painter for
                    // every segment, which already clips its mesh per column.
                    let cycle = clip.loop_cycle_ticks();
                    let len = clip.length_ticks;
                    let mut start = 0;
                    while start < len {
                        let end = (start + cycle).min(len);
                        let x0 = preview_tick_x(area, len, start);
                        let x1 = preview_tick_x(area, len, end).max(x0 + 1.0);
                        let sub = egui::Rect::from_min_max(
                            egui::pos2(x0, area.top()),
                            egui::pos2(x1, area.bottom()),
                        );
                        draw_waveform_peaks(
                            &painter,
                            sub,
                            &audio,
                            clip.offset_secs / audio.duration_secs(),
                            ((end - start) as f64 / cycle as f64)
                                * clip.source_duration_secs(&tempo)
                                / audio.duration_secs(),
                            clip.gain,
                            color,
                        );
                        start = end;
                    }
                }
            },
        );
        frame.textures_delta.clear();
        frame.shapes
    };
    let old_shapes = draw(false);
    assert!(
        old_shapes
            .iter()
            .any(|s| matches!(s.shape, egui::Shape::Mesh(_)))
    );
    assert_eq!(draw(true), old_shapes);
}
