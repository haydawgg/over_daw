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
