use super::*;

/// Colors live in theme.rs only: every other module names a token, so a
/// palette change is one edit there. (The theme's own submodules, such as
/// these tests, are exempt.)
#[test]
fn colors_are_only_defined_in_the_theme() {
    fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
        let theme_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/theme");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path != theme_dir {
                    visit(&path, found);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && path.file_name().is_some_and(|name| name != "theme.rs")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let literal = [
                        "Color32::from_rgb(",
                        "Color32::from_rgba_unmultiplied(",
                        "Color32::from_rgba_premultiplied(",
                        "Color32::from_gray(",
                        "Color32::from_white_alpha(",
                        "Color32::from_black_alpha(",
                        "Color32::WHITE",
                        "Color32::BLACK",
                    ]
                    .iter()
                    .any(|pat| {
                        line.split(pat).skip(1).any(|rest| {
                            // A blend of two colors computed at run time is fine.
                            !pat.ends_with('(') || rest.starts_with(|c: char| c.is_ascii_digit())
                        })
                    });
                    if literal {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(
        found.is_empty(),
        "hard-coded colors outside theme.rs: {found:?}"
    );
}

/// Raw text sizes stay on the type scale, so labels that belong together match.
#[test]
fn text_sizes_stay_on_the_type_scale() {
    fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    for pat in [".size(", "FontId::proportional(", "FontId::monospace("] {
                        for rest in line.split(pat).skip(1) {
                            let number = rest.split(')').next().unwrap_or_default();
                            if let Ok(size) = number.trim_end_matches("_f32").parse::<f32>()
                                && ![10.5, 12., 13., 15., 20., 24.].contains(&size)
                            {
                                found.push(format!("{}:{}: {size}", path.display(), n + 1));
                            }
                        }
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(found.is_empty(), "text sizes off the scale: {found:?}");
}

#[test]
fn text_colors_meet_wcag_aa_on_the_surfaces_they_sit_on() {
    use palette::*;
    for bg in [BG0, CANVAS, BG1, CARD, BG2, BG3] {
        assert!(
            contrast(TEXT_FAINT, bg) >= 4.5,
            "faint on {bg:?}: {}",
            contrast(TEXT_FAINT, bg)
        );
    }
    for bg in [BG0, CANVAS, BG1, CARD, BG2, BG3, BG4] {
        assert!(contrast(TEXT_MUTED, bg) >= 4.5, "muted on {bg:?}");
        assert!(contrast(TEXT, bg) >= 7.0, "text on {bg:?}");
    }
}

#[test]
fn size_padding_grows_monotonically_with_size() {
    assert!(Size::Small.pad() < Size::Medium.pad());
    assert!(Size::Medium.pad() < Size::Large.pad());
}

#[test]
fn parameter_units_format_and_parse() {
    assert_eq!(format_unit(0.65, Unit::Percent), "65 %");
    assert_eq!(format_unit(0.008, Unit::Seconds), "8.0 ms");
    assert_eq!(format_unit(0.16, Unit::Seconds), "160 ms");
    assert_eq!(format_unit(1.25, Unit::Seconds), "1.25 s");
    assert_eq!(format_unit(800.0, Unit::Hertz), "800 Hz");
    assert_eq!(format_unit(8000.0, Unit::Hertz), "8.0 kHz");
    assert_eq!(parse_unit("65 %", Unit::Percent), Some(0.65));
    assert_eq!(parse_unit("8 ms", Unit::Seconds), Some(0.008));
    assert_eq!(parse_unit("1.2 s", Unit::Seconds), Some(1.2));
    assert_eq!(parse_unit("250", Unit::Seconds), Some(0.25));
    assert_eq!(parse_unit("1.5", Unit::Seconds), Some(1.5));
    assert_eq!(parse_unit("8k", Unit::Hertz), Some(8000.0));
    assert_eq!(parse_unit("2.5 kHz", Unit::Hertz), Some(2500.0));
    assert_eq!(parse_unit("440 Hz", Unit::Hertz), Some(440.0));
    assert_eq!(parse_unit("loud", Unit::Percent), None);
    for (v, unit) in [
        (0.42, Unit::Percent),
        (0.3, Unit::Seconds),
        (12_000.0, Unit::Hertz),
    ] {
        let back = parse_unit(&format_unit(v, unit), unit).unwrap();
        assert!((back - v).abs() / v < 0.01, "{unit:?} {v} -> {back}");
    }
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn text_tokens_meet_contrast_targets() {
    use palette::*;
    assert!(contrast(TEXT, BG1) >= 12.0);
    assert!(
        contrast(TEXT_MUTED, BG1) >= 7.0,
        "{}",
        contrast(TEXT_MUTED, BG1)
    );
    assert!(
        contrast(TEXT_FAINT, BG1) >= 4.5,
        "{}",
        contrast(TEXT_FAINT, BG1)
    );
    assert!(contrast(TEXT, BG3) >= 9.0);
    assert!(
        contrast(role::ON_PRIMARY, role::ACCENT) >= 4.5,
        "{}",
        contrast(role::ON_PRIMARY, role::ACCENT)
    );
    assert!(
        contrast(role::ON_PRIMARY_CONTAINER, role::PRIMARY_CONTAINER) >= 7.0,
        "{}",
        contrast(role::ON_PRIMARY_CONTAINER, role::PRIMARY_CONTAINER)
    );
    assert!(
        contrast(role::ON_DANGER_CONTAINER, role::DANGER_CONTAINER) >= 7.0,
        "{}",
        contrast(role::ON_DANGER_CONTAINER, role::DANGER_CONTAINER)
    );
    assert!(contrast(role::READOUT, BG0) >= 9.0);
    assert!(contrast(role::PLAYHEAD, CANVAS) >= 7.0);
    for color in [
        role::RECORD,
        role::MUTE,
        role::SOLO,
        role::LOOP,
        role::MONITOR,
        role::METRONOME,
    ] {
        assert!(contrast(text_on(color), color) >= 4.5, "{color:?}");
    }
}

#[test]
fn record_and_mute_are_distinct_hues() {
    let hue = |c: Color32| egui::ecolor::Hsva::from(c).h;
    let d = (hue(role::RECORD) - hue(role::MUTE)).abs();
    let d = d.min(1.0 - d);
    assert!(d > 0.1, "record and mute hues are only {d} apart");
}

#[test]
fn active_loop_uses_dark_text_when_rendered() {
    let ctx = egui::Context::default();
    install(&ctx);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.add(Button::new("Loop").toggled(true, role::LOOP, OnStyle::Solid));
    });
    output.textures_delta.clear();
    let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
    assert!(meshes.iter().any(|primitive| {
        let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else {
            return false;
        };
        mesh.vertices
            .iter()
            .any(|v| v.color == palette::TEXT_ON_LIGHT)
    }));
}

#[test]
fn disabled_primary_button_uses_readable_m3_disabled_tokens() {
    // The disabled Export pill in Export WAV: a quiet BG3 wash with muted-but-
    // readable ink, never the filled primary's dark ink blended toward the panel.
    let look = Button::primary("Export").look(false, 0.0, 0.0);
    assert_eq!(look.fill, palette::BG3);
    assert_eq!(look.text, palette::TEXT_FAINT);
    let ratio = contrast(look.text, look.fill);
    assert!(ratio >= 3.5, "disabled Export contrast: {ratio}");
    // Secondary, Ghost, and Danger follow the same disabled tokens.
    for button in [
        Button::new("Cancel"),
        Button::new("Undo").kind(Kind::Ghost),
        Button::danger("Delete"),
    ] {
        let look = button.look(false, 0.0, 0.0);
        assert_eq!(look.text, palette::TEXT_FAINT);
        assert!(
            contrast(look.text, look.fill) >= 3.5,
            "{}: {}",
            button.text,
            contrast(look.text, look.fill)
        );
    }
    // Enabled primary keeps its AA ink on the accent fill.
    let enabled = Button::primary("Export").look(true, 0.0, 0.0);
    assert!(contrast(enabled.text, enabled.fill) >= 4.5);
}

#[test]
fn disabled_widgets_render_their_tokens_at_full_opacity() {
    // egui's blanket `disabled_alpha` dim is off (see `apply_style`); the themed
    // disabled tokens must reach the screen unmuted.
    let ctx = egui::Context::default();
    install(&ctx);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.add_enabled(false, Button::primary("Export"));
    });
    output.textures_delta.clear();
    let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
    assert!(
        meshes.iter().any(|primitive| {
            let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else {
                return false;
            };
            mesh.vertices.iter().any(|v| v.color == palette::BG3)
        }),
        "the disabled Primary must paint its exact BG3 token"
    );
}

#[test]
fn button_text_keeps_contrast_across_hover_and_press() {
    let check = |button: Button| {
        for hover in [0.0, 0.25, 0.5, 0.75, 1.0] {
            for press in [0.0, 1.0] {
                let look = button.look(true, hover, press);
                let ratio = contrast(look.text, look.fill);
                assert!(
                    ratio >= 4.5,
                    "{} at hover={hover}, press={press}: {ratio}",
                    button.text
                );
            }
        }
    };
    check(Button::primary("Primary"));
    check(Button::danger("Delete"));
    check(Button::new("Inspector").toggled(true, role::ACCENT, OnStyle::Tint));
    check(Button::new("Loop").toggled(true, role::LOOP, OnStyle::Tint));
    check(Button::new("Click").toggled(true, role::METRONOME, OnStyle::Tint));
    check(Button::new("Monitor").toggled(true, role::MONITOR, OnStyle::Tint));
    for color in [
        role::RECORD,
        role::MUTE,
        role::SOLO,
        role::LOOP,
        role::MONITOR,
        role::METRONOME,
        role::PLAY,
    ] {
        check(Button::new(format!("{color:?}")).toggled(true, color, OnStyle::Solid));
    }
}

/// A two-option segmented control driven one 60 Hz frame at a time.
struct Segments {
    ctx: egui::Context,
    choice: u8,
    time: f64,
}

/// One frame: the indicator, and for each label the x-span painted lit (if any)
/// and whether any part was painted unlit.
struct SegFrame {
    indicator: Rect,
    lit: [Option<egui::Rangef>; 2],
    unlit: [bool; 2],
    text_width: [f32; 2],
}

impl SegFrame {
    fn fully_lit(&self, label: usize) -> bool {
        !self.unlit[label]
            && self.lit[label].is_some_and(|x| x.span() >= self.text_width[label] - 0.5)
    }
}

impl Segments {
    fn new(reduced: bool) -> Self {
        let ctx = egui::Context::default();
        install(&ctx);
        set_reduced_motion(&ctx, reduced);
        let mut segments = Self {
            ctx,
            choice: 0,
            time: 0.0,
        };
        segments.frame(vec![]);
        segments
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> SegFrame {
        self.time += 1.0 / 60.0;
        let choice = &mut self.choice;
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| {
                segmented(
                    ui,
                    "view_test",
                    choice,
                    &[(0, "Arrange"), (1, "Mixer")],
                    Size::Medium,
                );
            },
        );
        output.textures_delta.clear();
        let mut frame = SegFrame {
            indicator: Rect::NOTHING,
            lit: [None; 2],
            unlit: [false; 2],
            text_width: [0.0; 2],
        };
        for clipped in &output.shapes {
            match &clipped.shape {
                egui::Shape::Rect(r) if r.fill == role::PRIMARY_CONTAINER => {
                    frame.indicator = r.rect;
                }
                egui::Shape::Text(t) => {
                    let label = match t.galley.text() {
                        "Arrange" => 0,
                        "Mixer" => 1,
                        _ => continue,
                    };
                    frame.text_width[label] = t.galley.size().x;
                    let shown =
                        Rect::from_min_size(t.pos, t.galley.size()).intersect(clipped.clip_rect);
                    if t.fallback_color == role::ON_PRIMARY_CONTAINER {
                        frame.lit[label] = Some(shown.x_range());
                    } else {
                        frame.unlit[label] = true;
                    }
                }
                _ => {}
            }
        }
        frame
    }

    /// Press and release at `x` on one row of the control.
    fn click(&mut self, x: f32) -> SegFrame {
        let at = pos2(x, 12.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(at), button(true)]);
        self.frame(vec![button(false)])
    }
}

#[test]
fn segmented_labels_are_lit_only_under_the_indicator() {
    // CR-133: on release the old label used to stay lit beside the new one even
    // though the indicator had not moved; now light follows the indicator.
    let mut seg = Segments::new(false);
    let rest = seg.frame(vec![]);
    assert!(rest.fully_lit(0) && rest.lit[1].is_none());
    let mixer_x = rest.indicator.right() + 20.0;
    let mut frames = vec![seg.click(mixer_x)];
    assert_eq!(seg.choice, 1);
    for _ in 0..40 {
        frames.push(seg.frame(vec![]));
    }
    for (n, frame) in frames.iter().enumerate() {
        let pill = frame.indicator.x_range();
        for lit in frame.lit.iter().flatten() {
            assert!(
                lit.min >= pill.min - 0.5 && lit.max <= pill.max + 0.5,
                "frame {n}: lit text {lit:?} outside the indicator {pill:?}"
            );
        }
    }
    assert!(
        frames[0].indicator.left() < rest.indicator.right(),
        "the click frame starts the slide rather than jumping"
    );
}

#[test]
fn segmented_pill_stretches_toward_the_new_label_then_settles_on_it() {
    let mut seg = Segments::new(false);
    let rest = seg.frame(vec![]).indicator;
    seg.click(rest.right() + 20.0);
    let mut stretched = false;
    let mut last = rest;
    for _ in 0..60 {
        let now = seg.frame(vec![]).indicator;
        // The leading edge runs ahead, so mid-way the pill is wider than at rest.
        stretched |= now.width() > rest.width() + 8.0;
        last = now;
    }
    assert!(stretched, "the pill stretched while travelling");
    let settled = seg.frame(vec![]);
    assert_eq!(settled.indicator, last, "settled and stopped moving");
    assert!(
        settled.indicator.left() >= rest.right() - 0.5,
        "sits on Mixer"
    );
    assert!(settled.fully_lit(1) && settled.lit[0].is_none());
}

#[test]
fn segmented_pill_reverses_mid_slide_without_queueing() {
    let mut seg = Segments::new(false);
    let rest = seg.frame(vec![]).indicator;
    seg.click(rest.right() + 20.0);
    seg.frame(vec![]);
    // Back to Arrange before the pill arrives.
    seg.click(rest.center().x);
    assert_eq!(seg.choice, 0);
    for _ in 0..60 {
        seg.frame(vec![]);
    }
    let settled = seg.frame(vec![]);
    assert!((settled.indicator.left() - rest.left()).abs() < 0.01);
    assert!((settled.indicator.right() - rest.right()).abs() < 0.01);
    assert!(settled.fully_lit(0) && settled.lit[1].is_none());
}

#[test]
fn reduced_motion_puts_the_segmented_pill_in_place_on_the_click_frame() {
    // CR-132: the indicator used to slide for 140 ms even with Reduce Motion on.
    let mut seg = Segments::new(true);
    let rest = seg.frame(vec![]).indicator;
    let now = seg.click(rest.right() + 20.0);
    assert!(
        now.indicator.left() >= rest.right() - 0.5,
        "{:?}",
        now.indicator
    );
    assert!(now.fully_lit(1) && now.lit[0].is_none());
}

#[test]
fn switch_and_dropdown_render_cleanly() {
    let ctx = egui::Context::default();
    install(&ctx);
    let mut on = true;
    let mut choice = 0;
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.add(Switch::new(&mut on).text("Monitor"));
        Dropdown::new("test_dd", "Option A").show(ui, |ui| {
            ui.selectable_value(&mut choice, 0, "Option A");
            ui.selectable_value(&mut choice, 1, "Option B");
        });
        segmented(
            ui,
            "test_seg",
            &mut choice,
            &[(0, "Arrange"), (1, "Mixer")],
            Size::Medium,
        );
    });
    for label in ["Monitor", "Option A", "Arrange", "Mixer"] {
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == label && t.visual_bounding_rect().is_positive()
            )), "missing widget label {label}");
    }
    assert!(on);
    assert_eq!(choice, 0);
    output.textures_delta.clear();
}

#[test]
fn stepped_slider_nudges_respect_shift_and_press_count() {
    let mut carry = 0.;
    let mut small = |n, fine| stepped_nudge(n, fine, 1., 0.0..=8., &mut carry);
    assert_eq!(small(1, true), 0.);
    assert_eq!(small(3, true), 0.);
    assert_eq!(small(1, true), 1.);
    assert_eq!(small(-5, true), -1.);
    assert_eq!(small(4, true), 0.);
    assert_eq!(small(2, false), 2.);
    assert_eq!(small(1, true), 0.);
    assert_eq!(stepped_nudge(1, true, 1., 0.0..=1000., &mut carry), 2.);
    assert_eq!(stepped_nudge(-2, false, 1., 0.0..=1000., &mut carry), -20.);
}
