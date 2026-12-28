//! The sample browser with a library far longer than the panel.

use super::*;
use std::path::PathBuf;

fn rows(window: &Window) -> Vec<(String, egui::Rect)> {
    let mut rows: Vec<_> = window
        .nodes
        .iter()
        .filter(|(label, ..)| label.starts_with("Loop ") && label.ends_with(".wav"))
        .map(|(label, _, rect)| (label.clone(), *rect))
        .collect();
    rows.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
    rows
}

#[test]
fn a_large_library_lays_out_only_the_rows_in_view() {
    let mut window = Window::new(1440.0, 900.0);
    window.app.samples.open = true;
    window.app.samples.files = (0..20_000)
        .map(|i| PathBuf::from(format!("/library/Pack {}/Loop {i:05}.wav", i / 500)))
        .collect();
    window.settle();

    let first = rows(&window);
    assert!(
        (10..80).contains(&first.len()),
        "{} rows laid out",
        first.len()
    );
    assert_eq!(first[0].0, "Loop 00000.wav");
    // Rows of one height, or the list would drift from its scrollbar.
    let pitch = first[1].1.center().y - first[0].1.center().y;
    for pair in first.windows(2) {
        assert!((pair[1].1.center().y - pair[0].1.center().y - pitch).abs() < 0.1);
        assert!(pair[0].1.bottom() <= pair[1].1.top() + 0.1, "rows overlap");
    }

    // Scrolling reaches the very last file.
    let over = first[3].1.center();
    for _ in 0..30 {
        window.step(vec![
            egui::Event::PointerMoved(over),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -100_000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
    window.settle();
    let last = rows(&window);
    assert_eq!(last.last().unwrap().0, "Loop 19999.wav");
    assert!(last.len() < 80);

    // The filter still searches everything.
    window.app.samples.filter = "loop 1234".into();
    window.settle();
    let found = rows(&window);
    assert_eq!(found.len(), 10);
    assert_eq!(found[0].0, "Loop 12340.wav");
}

#[test]
fn presets_audition_only_in_browser_and_require_explicit_load() {
    let mut w = Window::new(1280., 720.);
    w.app.set_sample_browser_open(true);
    w.app.samples.tab = crate::sample_browser::BrowserTab::Instruments;
    w.settle();
    let control = |w: &Window, label: &str| {
        w.nodes
            .iter()
            .find(|(name, _, _)| name == label)
            .unwrap_or_else(|| panic!("Missing {label}"))
            .2
            .center()
    };
    w.click_at(control(&w, "Presets"));
    w.settle();
    let history = w.app.edits.undo_len();
    w.step(key_stroke(egui::Key::ArrowDown));
    assert!(w.app.samples.preview_active());
    w.step(key_stroke(egui::Key::Escape));
    assert!(!w.app.samples.preview_active());
    w.click_at(control(&w, "Auto preview"));
    w.step(key_stroke(egui::Key::ArrowDown));
    assert!(!w.app.samples.preview_active());
    assert_eq!(history, w.app.edits.undo_len());
    w.click_at(w.find("Replace").center());
    assert_eq!(history + 1, w.app.edits.undo_len());
}
