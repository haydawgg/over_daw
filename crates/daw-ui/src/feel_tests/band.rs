//! A full grouped song at the window sizes people use: what only breaks when
//! rows are indented, audio is imported and the panes are crowded.

use super::*;
use crate::capture::Scenario;

const SIZES: [(f32, f32); 3] = [(1920., 1080.), (1280., 720.), (1000., 640.)];

fn band(scenario: Scenario, (width, height): (f32, f32)) -> Window {
    let mut w = Window::new(width, height);
    w.app.apply_capture_scenario(scenario);
    w.settle();
    w
}

fn node(w: &Window, label: &str) -> egui::Rect {
    w.nodes
        .iter()
        .find(|(text, _, _)| text == label)
        .unwrap_or_else(|| panic!("missing {label:?}"))
        .2
}

#[test]
fn group_members_keep_their_names_and_buttons_clear_of_the_group_bar() {
    for size in SIZES {
        for small in [false, true] {
            let mut w = band(Scenario::Band, size);
            if small {
                for track in &mut w.app.project.tracks {
                    track.lane_height = Some(40.0);
                }
                w.settle();
            }
            let project = &w.app.project;
            let mut members = 0;
            for &(id, row) in &w.app.timeline.last_track_header_rects {
                let track = project.track(id).unwrap();
                let Some(bus) = track.output_bus else {
                    continue;
                };
                assert!(project.track(bus).unwrap().is_group());
                members += 1;
                // The bar is 4 points wide, 10 in from the row's edge.
                let bar_right = row.left() + 14.0;
                let inside: Vec<_> = w
                    .nodes
                    .iter()
                    .filter(|(text, role, rect)| {
                        rect.intersect(row).is_positive()
                            && row.contains(rect.center())
                            && (*text == track.name && *role == Role::Label
                                || *role == Role::Button
                                    && ["Arm this", "Mute ·", "Solo ·", "Automation:"]
                                        .iter()
                                        .any(|start| text.starts_with(start)))
                    })
                    .collect();
                for (text, _, rect) in &inside {
                    assert!(
                        rect.left() >= bar_right,
                        "{text:?} {rect:?} under the bar at {size:?}"
                    );
                    if !small {
                        assert!(
                            rect.right() <= row.right() - 8.0,
                            "{text:?} {rect:?} leaves {row:?} at {size:?}"
                        );
                    }
                }
            }
            assert_eq!(members, 9);
        }
    }
}

#[test]
fn the_loading_spinner_stays_inside_the_status_bar() {
    for size in SIZES {
        let w = band(Scenario::BandAudio, size);
        let spinner = node(&w, "Loading audio");
        let bar = w.screen.with_min_y(w.screen.bottom() - 24.0);
        assert!(bar.contains_rect(spinner), "{spinner:?} at {size:?}");
    }
}

#[test]
fn the_synth_envelope_fits_the_devices_strip_at_its_default_height() {
    // The strip is squeezed below its default height in the smallest window.
    for size in &SIZES[..2] {
        let w = band(Scenario::BandDevices, *size);
        let graph = node(&w, "Envelope shape");
        assert!(
            graph.bottom() <= w.screen.bottom() - 24.0 && graph.height() >= 28.0,
            "{graph:?} at {size:?}"
        );
    }
    // With room to spare, every preset is still one click away.
    let mut w = band(Scenario::BandDevices, SIZES[0]);
    assert!(!w.nodes.iter().any(|n| n.0 == "Warm Sub"));
    w.app.layout.devices_under_height = 400.0;
    w.settle();
    w.find("Warm Sub");
}

#[test]
fn every_track_of_a_full_song_fits_split_view_and_mute_lines_up() {
    let mut w = band(Scenario::Band, SIZES[0]);
    let rows = |w: &Window| w.app.timeline.last_track_header_rects.clone();
    let (view, _) = w.app.timeline.last_tracks_viewport;
    assert_eq!(rows(&w).len(), w.app.project.tracks.len());
    for (_, row) in rows(&w) {
        assert!(
            view.contains_rect(row.shrink(0.5)),
            "{row:?} outside {view:?}"
        );
    }
    // One-line rows keep Mute in one column, whatever else a row shows.
    let mutes: Vec<_> = w
        .nodes
        .iter()
        .filter(|(text, role, rect)| {
            *role == Role::Button && text.starts_with("Mute ·") && view.contains(rect.center())
        })
        .map(|(_, _, rect)| rect.left())
        .collect();
    let returns = w
        .app
        .project
        .tracks
        .iter()
        .filter(|t| t.is_return())
        .count();
    let column = mutes[0];
    assert_eq!(
        mutes.iter().filter(|x| (**x - column).abs() < 1.0).count(),
        mutes.len() - returns,
        "{mutes:?}"
    );

    // A chosen size still wins, and few tracks are never blown up to fill.
    w.app.timeline.fit_rows = false;
    w.settle();
    assert_eq!(rows(&w)[0].1.height(), crate::timeline::TRACK_ROW_HEIGHT);
    let mut few = Window::new(1920., 1080.);
    few.settle();
    assert_eq!(rows(&few)[0].1.height(), crate::timeline::TRACK_ROW_HEIGHT);
}

#[test]
fn the_grid_runs_to_the_end_of_the_view_on_a_short_song() {
    let mut w = band(Scenario::Band, SIZES[0]);
    let (view, _) = w.app.timeline.last_tracks_viewport;
    let right = |w: &Window| w.app.timeline.last_lane_rects[0].1.right();
    assert!((right(&w) - view.right()).abs() < 2.0, "{}", right(&w));
    // Zoomed in, the song is wider than the view and scrolls as before.
    w.app.timeline.pixels_per_beat = 60.0;
    w.settle();
    assert!(right(&w) > view.right() + 1000.0);
}

#[test]
fn a_tall_inspector_opens_its_sections_and_a_short_one_keeps_them_folded() {
    let has = |w: &Window, label: &str| w.nodes.iter().any(|n| n.0 == label);
    let trim = "Drag or type a trim in dB (−24 to +24)";
    let mut w = band(Scenario::Band, SIZES[0]);
    assert!(has(&w, trim));
    let header = node(&w, "Trim, Width & Polarity");
    w.click_at(header.center());
    w.settle();
    assert!(!has(&w, trim), "still folds by hand");
    assert!(!has(&band(Scenario::Band, SIZES[1]), trim));
}

#[test]
fn the_mixer_shows_each_filter_once() {
    // Few enough strips that the selected channel's panel has room.
    let mut w = Window::new(1920., 1080.);
    w.view(true);
    w.settle();
    let strips = w.app.project.tracks.iter().filter(|t| !t.is_vca()).count();
    w.find("+ Add FX");
    let filters = w.nodes.iter().filter(|n| n.0 == "High-pass").count();
    assert_eq!(filters, strips);
}
