//! Opt-in egui arrangement-frame benchmark. Exercises the normal timeline UI
//! and tessellator; excludes the graphics driver, compositor and physical I/O.
use super::*;

const CYCLE: u64 = 7_680;
const NOTES_PER_CYCLE: u64 = 12;
const WARMUP: u32 = 20;
const SAMPLES: u32 = 100;

fn arrangement(track_count: u32, repeats: u64) -> Project {
    let mut project = crate::empty_project();
    project.name = "Looped arrangement viewport".into();
    project.tracks.clear();
    for index in 0..track_count {
        let name = format!("Layer {}", index + 1);
        let track = project.add_track(&name).unwrap();
        let clip = project.add_clip(track, &name, 0, CYCLE).unwrap();
        for step in 0..NOTES_PER_CYCLE {
            project
                .add_note(
                    track,
                    clip,
                    48 + ((step * 7 + u64::from(index)) % 24) as u8,
                    91,
                    step * 640,
                    480,
                )
                .unwrap();
        }
        let clip = project.clip_mut(track, clip).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(CYCLE);
        clip.length_ticks = repeats * CYCLE;
    }
    project.validate_loop_budgets().unwrap();
    project
}

#[test]
#[ignore = "manual CPU frame benchmark; not an absolute timing assertion"]
fn arrangement_viewport_frame_perf() {
    if let Some(path) = std::env::var_os("OVERDAW_VIEWPORT_FIXTURE") {
        arrangement(8, 512)
            .save_to_file(std::path::Path::new(&path))
            .unwrap();
    }
    for (name, tracks, repeats, zoom, first_tick) in [
        ("small-all-visible", 2, 4_u64, 30., 0_u64),
        ("song-zoomed", 8, 64, 120., 100 * 3_840 + 1_760),
        ("dense-zoomed", 8, 512, 120., 800 * 3_840 + 1_760),
        ("dense-overview", 8, 512, 0.25, 0),
    ] {
        let mut project = arrangement(tracks, repeats);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let cache = AudioBufferCache::default();
        let mut view = TimelineView {
            pixels_per_beat: zoom,
            pending_scroll_tick: Some(first_tick),
            ..TimelineView::default()
        };
        let mut selected_track = Some(project.tracks[0].id);
        let mut selected_clip = None;
        let mut focus = EditorFocus::Timeline;
        let canvas_bars = (repeats * (CYCLE / 3_840)) as u32;

        let mut paint = Vec::new();
        let mut tess = Vec::new();
        let mut total = Vec::new();
        let mut shapes = Vec::new();
        for frame in 0..WARMUP + SAMPLES {
            let start = std::time::Instant::now();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1_280., 720.),
                    )),
                    focused: true,
                    time: Some(f64::from(frame) / 60.),
                    ..Default::default()
                },
                |ui| {
                    std::hint::black_box(view.ui(
                        ui,
                        &mut project,
                        &cache,
                        &mut selected_track,
                        &mut selected_clip,
                        &mut focus,
                        0,
                        canvas_bars,
                        None,
                        None,
                    ));
                },
            );
            let paint_time = start.elapsed();
            let count = output.shapes.len();
            let tess_start = std::time::Instant::now();
            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
            std::hint::black_box(&primitives);
            let tess_time = tess_start.elapsed();
            // Texture upload is deliberately outside this CPU-only benchmark.
            output.textures_delta.clear();
            if frame >= WARMUP {
                paint.push(paint_time.as_secs_f64() * 1_000.);
                tess.push(tess_time.as_secs_f64() * 1_000.);
                total.push((paint_time + tess_time).as_secs_f64() * 1_000.);
                shapes.push(count);
            }
        }

        let report = |mut times: Vec<f64>| {
            times.sort_unstable_by(f64::total_cmp);
            let index = |percent: usize| (times.len() * percent).div_ceil(100) - 1;
            (times[index(50)], times[index(95)])
        };
        let (paint_p50, paint_p95) = report(paint);
        let (tess_p50, tess_p95) = report(tess);
        let (total_p50, total_p95) = report(total);
        println!(
            "{name}, viewport={:?}, samples={SAMPLES}, paint_ms={paint_p50:.4}/{paint_p95:.4}, \
             tess_ms={tess_p50:.4}/{tess_p95:.4}, total_ms={total_p50:.4}/{total_p95:.4}, \
             shapes={}..{}",
            view.viewport_ticks,
            shapes.iter().min().unwrap(),
            shapes.iter().max().unwrap(),
        );
    }
}
