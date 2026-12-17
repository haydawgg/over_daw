//! OverDAW design system: Material 3–inspired dark tonal surfaces, semantic role colors,
//! typography, vector icons, and reusable workstation widgets.
//!
//! Rules of thumb:
//! - Prefer tonal surface stepping (`BG0` -> `BG1` -> `CARD` -> `BG3`) over heavy borders.
//! - One **Primary** button per view (the action the view exists for).
//! - **Secondary** for ordinary actions, **Ghost** inside toolbars, **Danger** for
//!   destructive actions (red appears on hover / focus, not at rest).
//! - Each on-state color has exactly one meaning (see [`role`]).
//! - Heights come from [`Size`] (20 / 24 / 32 pt); radii from [`radius`] (4 / 8 / 12 / 16 pt).

// The full kit is ported ahead of the surfaces that use it; later passes adopt the rest.
#![allow(dead_code)]

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, FontId, Margin, Pos2, Rect, Response, Sense,
    Shadow, Stroke, StrokeKind, Ui, Vec2, Widget, pos2, vec2,
};

/// 4-step Material 3 Pro Studio corner radius ramp.
pub mod radius {
    /// Notes, value boxes, keycaps, meter wells, progress tracks.
    pub const XS: u8 = 4;
    /// Buttons, track cards, clip cards, workspace wells, segmented tracks.
    pub const SM: u8 = 8;
    /// Inspector cards, transport capsules, popovers, snackbars, menus.
    pub const MD: u8 = 12;
    /// Dialogs and command palette.
    pub const LG: u8 = 16;
}

/// Surface and text colors (Material 3 Dark cool slate-navy tonal ramp).
pub mod palette {
    use eframe::egui::Color32;

    /// Deepest window/recessed background behind panels and readouts (`surface_dim`).
    pub const BG0: Color32 = Color32::from_rgb(14, 17, 23);
    /// Recessed workspace canvas (timeline lanes, piano grid).
    pub const CANVAS: Color32 = Color32::from_rgb(13, 16, 23);
    /// Alternate bar shading on the canvas (zebra bars).
    pub const CANVAS_ALT: Color32 = Color32::from_rgb(17, 21, 30);
    /// Pinned ruler strips above editing canvases.
    pub const RULER: Color32 = Color32::from_rgb(20, 24, 33);
    /// Primary panels (`surface`).
    pub const BG1: Color32 = Color32::from_rgb(20, 24, 33);
    /// Tonal cards sitting on `BG1` (`surface_container`).
    pub const CARD: Color32 = Color32::from_rgb(27, 32, 44);
    /// Raised surfaces: dialogs, menus, popovers, snackbars (`surface_container_high`).
    pub const BG2: Color32 = Color32::from_rgb(34, 40, 54);
    /// Controls at rest (`surface_container_highest`).
    pub const BG3: Color32 = Color32::from_rgb(42, 50, 66);
    /// Controls on hover.
    pub const BG4: Color32 = Color32::from_rgb(51, 61, 79);
    /// Subtle structural hairline between sections (`outline_variant`, ~7% white).
    pub const DIVIDER: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
    /// Subtle hairline for tonal outlines (~7% white).
    pub const CARD_BORDER: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
    /// Control borders and text inputs (`outline`, ~16% white).
    pub const BORDER: Color32 = Color32::from_rgba_premultiplied(41, 41, 41, 41);
    /// Borders on hover / emphasis (~28% white).
    pub const BORDER_STRONG: Color32 = Color32::from_rgba_premultiplied(72, 72, 72, 72);
    /// Primary text.
    pub const TEXT: Color32 = Color32::from_rgb(228, 233, 241);
    /// Secondary text and labels (≥ 7:1 on BG1).
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(166, 176, 194);
    /// Recessed display wells: device graphs, meter bodies, velocity lanes.
    pub const WELL: Color32 = Color32::from_rgb(18, 22, 28);
    /// Unlit meter columns and lane headers, one step above a well.
    pub const WELL_RAISED: Color32 = Color32::from_rgb(28, 33, 42);
    /// Hairline around mixer strips and track headers when not selected.
    pub const STRIP_BORDER: Color32 = Color32::from_rgb(44, 50, 62);
    /// Hints and disabled text (≥ 4.5:1 on BG0 through BG3).
    pub const TEXT_FAINT: Color32 = Color32::from_rgb(146, 156, 176);
    /// Text on light fills (amber, gold, teal).
    pub const TEXT_ON_LIGHT: Color32 = Color32::from_rgb(16, 19, 25);
    /// Brightest text: track names and active key labels.
    pub const TEXT_BRIGHT: Color32 = Color32::from_rgb(224, 232, 242);
    /// Placeholder text inside editors ("Audio unavailable").
    pub const TEXT_DIM: Color32 = Color32::from_rgb(155, 168, 185);
    /// Text on a marker's flag.
    pub const TEXT_ON_MARKER: Color32 = Color32::from_rgb(28, 22, 20);
    /// Pure white for selected handles, text on colored clips and light tints.
    /// Use [`super::alpha`] for the translucent hairlines and glints.
    pub const HIGHLIGHT: Color32 = Color32::WHITE;
    /// Pure black for handle outlines and shading, usually through [`super::alpha`].
    pub const SHADOW: Color32 = Color32::BLACK;
    /// Near-black wash for out-of-range areas, fade masks and tick shadows.
    pub const SCRIM: Color32 = Color32::from_rgb(8, 10, 14);
    /// Outline of editor wells, velocity lanes and device meters.
    pub const LINE: Color32 = Color32::from_rgb(42, 48, 60);
    /// Center and guide lines inside device displays and lanes.
    pub const LINE_SOFT: Color32 = Color32::from_rgb(64, 72, 86);
    /// Line between arrangement lanes, and idle grips.
    pub const LANE_DIVIDER: Color32 = Color32::from_rgb(40, 46, 58);
    /// Sunken strips: rulers, the piano-roll key gutter, lane labels.
    pub const SUNKEN: Color32 = Color32::from_rgb(24, 28, 36);
    /// Section headers in the track list, and idle drum pads.
    pub const HEADER: Color32 = Color32::from_rgb(30, 35, 44);
    /// Automation lane headers in the track list.
    pub const LANE_HEADER: Color32 = Color32::from_rgb(32, 38, 48);
    /// The master bus's automation lane headers.
    pub const MASTER_LANE_HEADER: Color32 = Color32::from_rgb(28, 38, 46);
    /// Selected row in the track list.
    pub const SELECTED_ROW: Color32 = Color32::from_rgb(40, 48, 62);
    /// Filler below the last track.
    pub const SPACER: Color32 = Color32::from_rgb(26, 30, 38);
    /// Outline of the pinned master strip.
    pub const MASTER_EDGE: Color32 = Color32::from_rgb(76, 118, 162);
    /// Muted clips.
    pub const MUTED_FILL: Color32 = Color32::from_rgb(66, 72, 82);
    /// Notes and velocity bars past the clip's end.
    pub const DISABLED: Color32 = Color32::from_rgb(76, 82, 92);
}

/// Editor grids: piano-roll rows, arrangement lanes and rulers.
pub mod grid {
    use eframe::egui::Color32;

    /// Piano-roll row (white key).
    pub const ROW: Color32 = Color32::from_rgb(20, 24, 31);
    /// Piano-roll row for each C.
    pub const ROW_C: Color32 = Color32::from_rgb(24, 29, 38);
    /// Piano-roll row (black key).
    pub const ROW_BLACK: Color32 = super::palette::BG0;
    /// Rows in the chosen scale, the root and the rest.
    pub const ROW_ROOT: Color32 = Color32::from_rgb(33, 42, 58);
    pub const ROW_IN_SCALE: Color32 = Color32::from_rgb(23, 28, 37);
    /// Rows outside the chosen scale.
    pub const ROW_OFF_SCALE: Color32 = Color32::from_rgb(11, 13, 18);
    /// Octave lines in the piano roll, bar lines in the arrangement.
    pub const MAJOR_LINE: Color32 = Color32::from_rgb(48, 56, 70);
    /// Row lines in the piano roll, beat lines in the arrangement.
    pub const MINOR_LINE: Color32 = Color32::from_rgb(31, 36, 46);
    /// Piano-roll vertical lines: bar, beat and subdivision.
    pub const BAR_LINE: Color32 = Color32::from_rgb(84, 96, 118);
    pub const BEAT_LINE: Color32 = Color32::from_rgb(52, 60, 74);
    pub const SUB_LINE: Color32 = Color32::from_rgb(34, 40, 50);
    /// Arrangement lane background.
    pub const LANE: Color32 = Color32::from_rgb(15, 18, 25);
    /// Lane of the selected track.
    pub const LANE_SELECTED: Color32 = Color32::from_rgb(24, 29, 38);
    /// Odd lanes (zebra striping).
    pub const LANE_ALT: Color32 = Color32::from_rgb(19, 22, 30);
    /// Odd take lanes.
    pub const TAKE_ALT: Color32 = Color32::from_rgb(20, 24, 32);
    /// The piano roll's ruler strip.
    pub const RULER: Color32 = Color32::from_rgb(30, 38, 50);
    /// Bar numbers on the rulers.
    pub const RULER_TEXT: Color32 = Color32::from_rgb(192, 204, 220);
    /// Ruler ticks for bars and beats.
    pub const RULER_BAR: Color32 = Color32::from_rgb(108, 122, 144);
    pub const RULER_BEAT: Color32 = Color32::from_rgb(56, 64, 78);
    /// End of a MIDI clip and its loop repeats in the piano roll.
    pub const CLIP_END: Color32 = Color32::from_rgb(200, 120, 80);
    /// Rubber-band selection.
    pub const MARQUEE: Color32 = Color32::from_rgb(122, 224, 255);
    /// Note preview lines inside clips (used translucent).
    pub const CLIP_LINE: Color32 = Color32::from_rgb(200, 205, 215);
    /// Outline of unselected notes.
    pub const NOTE_EDGE: Color32 = Color32::from_rgb(24, 58, 86);
}

/// Keys: the piano roll's keyboard and the on-screen typing keyboard.
pub mod keys {
    use eframe::egui::Color32;

    /// Piano-roll white key and the lighter key used in other views.
    pub const WHITE: Color32 = Color32::from_rgb(214, 220, 230);
    pub const WHITE_ALT: Color32 = Color32::from_rgb(203, 210, 222);
    /// Piano-roll black key and its top edge.
    pub const BLACK: Color32 = Color32::from_rgb(26, 31, 40);
    pub const BLACK_TOP: Color32 = Color32::from_rgb(58, 66, 80);
    /// Divider between white keys.
    pub const DIVIDER: Color32 = Color32::from_rgb(120, 128, 142);
    /// Line under each key row.
    pub const ROW_EDGE: Color32 = Color32::from_rgb(66, 74, 88);
    /// On-screen typing keyboard: white and black keys, idle and held.
    pub const TYPING_WHITE: Color32 = Color32::from_rgb(238, 241, 246);
    pub const TYPING_WHITE_ACTIVE: Color32 = Color32::from_rgb(104, 212, 255);
    pub const TYPING_BLACK: Color32 = Color32::from_rgb(28, 32, 40);
    pub const TYPING_BLACK_ACTIVE: Color32 = Color32::from_rgb(66, 178, 238);
    /// Typing keyboard outlines.
    pub const TYPING_EDGE: Color32 = Color32::from_rgb(70, 78, 92);
    pub const TYPING_BLACK_EDGE: Color32 = Color32::from_rgb(12, 15, 20);
    /// Typing keyboard labels: octave names and key hints.
    pub const TYPING_LABEL: Color32 = Color32::from_rgb(48, 56, 68);
    pub const TYPING_HINT: Color32 = Color32::from_rgb(110, 120, 136);
    pub const TYPING_BLACK_HINT: Color32 = Color32::from_rgb(200, 210, 224);
    /// Drum-kit rows in the piano roll's key gutter.
    pub const DRUM: Color32 = Color32::from_rgb(32, 38, 48);
}

/// Track identity colors. The hues stay clear of the role colors that sit
/// beside them on track headers (record red, solo amber, loop gold, monitor
/// teal, mute magenta), so a track color never reads as a button state.
pub mod track {
    use eframe::egui::Color32;

    pub const SKY: Color32 = Color32::from_rgb(76, 178, 232);
    pub const ROSE: Color32 = Color32::from_rgb(232, 128, 156);
    pub const EMERALD: Color32 = Color32::from_rgb(92, 198, 124);
    pub const VIOLET: Color32 = Color32::from_rgb(164, 134, 240);
    pub const LIME: Color32 = Color32::from_rgb(174, 206, 92);
    pub const PERIWINKLE: Color32 = Color32::from_rgb(118, 144, 244);
    pub const SAGE: Color32 = Color32::from_rgb(148, 186, 140);
    pub const STEEL: Color32 = Color32::from_rgb(150, 166, 192);
}

/// Level meters, peak holds and gain reduction.
pub mod meter {
    use eframe::egui::Color32;

    /// Lit meter zones: up to -12 dB, up to -3 dB, and above.
    pub const LOW: Color32 = Color32::from_rgb(88, 212, 130);
    pub const MID: Color32 = Color32::from_rgb(245, 188, 66);
    pub const HIGH: Color32 = Color32::from_rgb(235, 78, 78);
    /// Clip light.
    pub const CLIP: Color32 = Color32::from_rgb(238, 62, 62);
    /// Peak-hold line, normally and near 0 dB.
    pub const HOLD: Color32 = Color32::from_rgb(220, 238, 255);
    pub const HOLD_HOT: Color32 = Color32::from_rgb(255, 110, 110);
    /// Compressor gain reduction.
    pub const REDUCTION: Color32 = Color32::from_rgb(245, 118, 102);
    /// Spectrum analyzer fill, edge and peak hold (used translucent).
    pub const SPECTRUM: Color32 = Color32::from_rgb(120, 170, 255);
    pub const SPECTRUM_EDGE: Color32 = Color32::from_rgb(140, 185, 255);
    pub const SPECTRUM_PEAK: Color32 = Color32::from_rgb(168, 210, 255);
}

/// `c` with alpha `a` (0 to 255), for the translucent forms of a token.
pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Height of the loop band along the top of the arrangement and clip rulers.
pub const LOOP_BAND_H: f32 = 4.0;
/// Height of that band's end brackets.
pub const LOOP_BRACKET_H: f32 = 10.0;

/// One color per meaning (Material 3 Dark semantic tokens).
pub mod role {
    use eframe::egui::Color32;

    /// Primary M3 Dark accent (`#8AB4F8` Google Dark Blue).
    pub const ACCENT: Color32 = Color32::from_rgb(138, 180, 248);
    /// Ink on filled Primary buttons (`#062E6F`, WCAG AA/AAA on `ACCENT`).
    pub const ON_PRIMARY: Color32 = Color32::from_rgb(6, 46, 111);
    /// Tonal container for selected segments & active tonal chips (`#1D3557`).
    pub const PRIMARY_CONTAINER: Color32 = Color32::from_rgb(29, 53, 87);
    /// Text/icon inside `PRIMARY_CONTAINER` (`#D3E3FD`).
    pub const ON_PRIMARY_CONTAINER: Color32 = Color32::from_rgb(211, 227, 253);
    /// Hover accent (`#A8C7FA`).
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(168, 199, 250);
    /// Unified keyboard focus ring across all editors.
    pub const FOCUS: Color32 = ACCENT;
    /// Playhead needle and scrubber handle.
    pub const PLAYHEAD: Color32 = Color32::from_rgb(110, 214, 255);
    /// Studio transport / dBFS numeric readout ink (`#E4E9F1`).
    pub const READOUT: Color32 = Color32::from_rgb(228, 233, 241);
    /// Record arm and recording.
    pub const RECORD: Color32 = Color32::from_rgb(198, 60, 68);
    /// Mute (magenta-rose: distinct hue from record red).
    pub const MUTE: Color32 = Color32::from_rgb(202, 100, 180);
    /// Solo.
    pub const SOLO: Color32 = Color32::from_rgb(232, 158, 56);
    /// Transport loop.
    pub const LOOP: Color32 = Color32::from_rgb(220, 196, 98);
    /// Input monitoring.
    pub const MONITOR: Color32 = Color32::from_rgb(66, 188, 164);
    /// Metronome.
    pub const METRONOME: Color32 = Color32::from_rgb(154, 130, 238);
    /// Playing transport.
    pub const PLAY: Color32 = Color32::from_rgb(76, 188, 120);
    /// Destructive actions.
    pub const DANGER: Color32 = Color32::from_rgb(218, 82, 82);
    /// M3 Dark error container (`#3B1E24`) for error snackbars and alerts.
    pub const DANGER_CONTAINER: Color32 = Color32::from_rgb(59, 30, 36);
    /// Text/icon on `DANGER_CONTAINER` (`#FFB4AB`).
    pub const ON_DANGER_CONTAINER: Color32 = Color32::from_rgb(255, 180, 171);
    /// Audio online indicator.
    pub const ONLINE: Color32 = Color32::from_rgb(76, 188, 120);
    /// Live numeric displays: playhead, timecode, master level.
    pub const DISPLAY: Color32 = READOUT;
    /// Where a dragged file or clip will land.
    pub const DROP_TARGET: Color32 = PLAY;
    /// Timeline markers.
    pub const MARKER: Color32 = Color32::from_rgb(242, 154, 118);
    /// Automation lanes.
    pub const AUTO_VOLUME: Color32 = Color32::from_rgb(242, 192, 104);
    pub const AUTO_PAN: Color32 = Color32::from_rgb(128, 206, 246);
    pub const AUTO_PARAM: Color32 = Color32::from_rgb(192, 152, 246);
    /// The playhead line across the editors and the overview needle.
    pub const PLAYHEAD_LINE: Color32 = Color32::from_rgb(110, 232, 255);
    /// A take being recorded: fill, outline and live waveform.
    pub const REC_FILL: Color32 = Color32::from_rgb(150, 38, 46);
    pub const REC_EDGE: Color32 = Color32::from_rgb(255, 118, 118);
    pub const REC_WAVE: Color32 = Color32::from_rgb(255, 214, 214);
    /// A clip whose audio file is missing: fill and outline.
    pub const MISSING: Color32 = Color32::from_rgb(94, 44, 52);
    pub const MISSING_EDGE: Color32 = Color32::from_rgb(220, 108, 108);
    /// Dropouts found in recorded audio (used translucent).
    pub const DROPOUT: Color32 = Color32::from_rgb(255, 76, 56);
    /// MIDI Learn: armed glow, armed badge and the learn panel.
    pub const LEARN: Color32 = Color32::from_rgb(168, 120, 255);
    pub const LEARN_LINE: Color32 = Color32::from_rgb(196, 150, 255);
    pub const LEARN_BADGE: Color32 = Color32::from_rgb(130, 82, 220);
    pub const LEARN_PANEL: Color32 = Color32::from_rgb(88, 58, 170);
    /// MIDI Learn: a mapped control's glow and badge.
    pub const MAPPED: Color32 = Color32::from_rgb(92, 198, 255);
    pub const MAPPED_BADGE: Color32 = Color32::from_rgb(28, 76, 112);
    /// The visible window in the song overview.
    pub const OVERVIEW_WINDOW: Color32 = Color32::from_rgb(136, 178, 205);
    /// Drop preview when placing a file in the arrangement (used translucent).
    pub const PLACEMENT: Color32 = Color32::from_rgb(90, 180, 214);
    /// Audio clip editor: waveform, its well and its outline.
    pub const WAVEFORM: Color32 = Color32::from_rgb(138, 246, 222);
    pub const WAVE_WELL: Color32 = Color32::from_rgb(20, 26, 32);
    pub const WAVE_EDGE: Color32 = Color32::from_rgb(56, 84, 92);
    /// Warp markers.
    pub const WARP: Color32 = Color32::from_rgb(255, 196, 96);
}

/// Soft shadow for popovers, menus, and snackbars.
pub const SHADOW_POPUP: Shadow = Shadow {
    offset: [0, 4],
    blur: 14,
    spread: 0,
    color: Color32::from_black_alpha(115),
};

/// Deeper shadow for modal sheets and floating tool windows.
pub const SHADOW_ELEVATED: Shadow = Shadow {
    offset: [0, 8],
    blur: 24,
    spread: 0,
    color: Color32::from_black_alpha(150),
};

/// Font family for semibold UI text (falls back to the regular face).
pub fn semibold() -> FontFamily {
    FontFamily::Name("ui-semibold".into())
}

pub(crate) fn medium() -> FontFamily {
    FontFamily::Name("ui-medium".into())
}

/// 5-step Material 3 Pro Studio type scale (zero sub-10 pt text).
pub mod typography {
    use super::*;

    /// 15 pt JetBrains Mono tabular readout (Position, BPM, Meter, Loop bounds).
    pub fn readout() -> FontId {
        FontId::new(15.0, FontFamily::Monospace)
    }

    /// 15 pt Inter SemiBold (Window titles, empty-state heading, Inspector track title).
    pub fn title() -> FontId {
        FontId::new(15.0, semibold())
    }

    /// 13 pt Inter Regular (Buttons, menu items, settings labels, command palette rows).
    pub fn body() -> FontId {
        FontId::new(13.0, FontFamily::Proportional)
    }

    /// 13 pt Inter Medium.
    pub fn body_medium() -> FontId {
        FontId::new(13.0, medium())
    }

    /// 12 pt Inter Medium (Toolbar controls, Inspector row captions, clip titles).
    pub fn label() -> FontId {
        FontId::new(12.0, medium())
    }

    /// 12 pt Inter Regular.
    pub fn label_regular() -> FontId {
        FontId::new(12.0, FontFamily::Proportional)
    }

    /// 12 pt JetBrains Mono Regular (Parameter value boxes, readouts).
    pub fn label_mono() -> FontId {
        FontId::new(12.0, FontFamily::Monospace)
    }

    /// 10.5 pt Inter SemiBold uppercase (Card overlines, badges).
    pub fn micro() -> FontId {
        FontId::new(10.5, semibold())
    }

    /// 10.5 pt JetBrains Mono Regular (Meter dB ticks, keycaps, gutter pitch labels).
    pub fn micro_mono() -> FontId {
        FontId::new(10.5, FontFamily::Monospace)
    }
}

/// Loads the UI typeface and installs the type scale and widget visuals.
pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(egui::Theme::Dark, apply_style);
}

/// Bundle the same fonts on every platform (Inter in three weights, JetBrains Mono NL for
/// numbers), retaining egui's glyph fallbacks.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (family, name, bytes) in [
        (
            FontFamily::Proportional,
            "Inter Regular",
            include_bytes!("../assets/inter/Inter-Regular.ttf").as_slice(),
        ),
        (
            medium(),
            "Inter Medium",
            include_bytes!("../assets/inter/Inter-Medium.ttf").as_slice(),
        ),
        (
            semibold(),
            "Inter SemiBold",
            include_bytes!("../assets/inter/Inter-SemiBold.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        let mut faces = fallback.clone();
        faces.insert(0, name.into());
        fonts.families.insert(family, faces);
    }
    fonts.font_data.insert(
        "JetBrains Mono NL".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/jetbrains-mono/JetBrainsMonoNL-Regular.ttf"
        ))),
    );
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "JetBrains Mono NL".into());
    ctx.set_fonts(fonts);
}

fn apply_style(style: &mut egui::Style) {
    use egui::{TextStyle, style::WidgetVisuals};
    use palette::*;

    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(10.5, FontFamily::Proportional),
        ),
        (TextStyle::Body, typography::body()),
        (TextStyle::Button, typography::body_medium()),
        (TextStyle::Heading, typography::title()),
        (TextStyle::Monospace, typography::label_mono()),
    ]
    .into();

    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = BG1;
    v.window_fill = BG2;
    v.faint_bg_color = CARD;
    v.extreme_bg_color = BG0;
    v.text_edit_bg_color = Some(BG0);
    v.window_stroke = Stroke::new(1.0, DIVIDER);
    v.window_corner_radius = CornerRadius::same(radius::LG);
    v.window_shadow = SHADOW_ELEVATED;
    v.menu_corner_radius = CornerRadius::same(radius::MD);
    v.popup_shadow = SHADOW_POPUP;
    v.weak_text_color = Some(TEXT_FAINT);
    v.hyperlink_color = role::ACCENT;
    v.error_fg_color = role::ON_DANGER_CONTAINER;
    v.warn_fg_color = role::SOLO;
    v.selection.bg_fill = role::PRIMARY_CONTAINER;
    v.selection.stroke = Stroke::new(1.0, role::ON_PRIMARY_CONTAINER);
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.55 };
    v.slider_trailing_fill = true;

    let widget = |weak_bg: Color32, bg: Color32, border: Color32, fg: Color32, expansion: f32| {
        WidgetVisuals {
            bg_fill: bg,
            weak_bg_fill: weak_bg,
            bg_stroke: Stroke::new(1.0, border),
            corner_radius: CornerRadius::same(radius::SM),
            fg_stroke: Stroke::new(1.0, fg),
            expansion,
        }
    };
    v.widgets.noninteractive = widget(CARD, BG1, DIVIDER, TEXT_MUTED, 0.0);
    v.widgets.inactive = widget(BG3, BG0, BORDER, TEXT, 0.0);
    v.widgets.hovered = widget(BG4, BG0, BORDER_STRONG, Color32::WHITE, 0.0);
    v.widgets.active = widget(BG4, BG2, role::ACCENT, Color32::WHITE, 0.0);
    v.widgets.open = widget(BG4, BG3, role::ACCENT, Color32::WHITE, 0.0);
    // Themed widgets carry their own Material 3 disabled tokens (quiet BG3 wash +
    // TEXT_FAINT ink); egui's blanket 50 % opacity dim would mute those tokens a
    // second time and push disabled text below 3.5:1 contrast.
    v.disabled_alpha = 1.0;

    let s = &mut style.spacing;
    s.item_spacing = vec2(8.0, 8.0);
    s.button_padding = vec2(12.0, 4.0);
    s.interact_size = vec2(40.0, 24.0);
    s.menu_margin = Margin::same(8);
    s.window_margin = Margin::same(16);
    s.slider_rail_height = 4.0;
    // Floating scroll bars drew their thumb in near-white text ink at up to full
    // opacity, the brightest thing on screen. Keep them a quiet grey that only
    // brightens while hovered or dragged.
    s.scroll.active_handle_opacity = 0.35;
    s.scroll.interact_handle_opacity = 0.6;
    style.drag_value_text_style = egui::TextStyle::Monospace;
    style.animation_time = ANIMATION_TIME;
}

/// Seconds for egui's eased transitions and the app's own glides.
const ANIMATION_TIME: f32 = 0.12;

/// Reduce Motion: zero animation time turns off egui's eased transitions, the
/// timeline's zoom and follow glides, and the pulsing record indicators.
pub fn set_reduced_motion(ctx: &egui::Context, reduced: bool) {
    let time = if reduced { 0.0 } else { ANIMATION_TIME };
    ctx.style_mut_of(egui::Theme::Dark, |style| style.animation_time = time);
}

fn reduced_motion(ctx: &egui::Context) -> bool {
    crate::motion::reduced(ctx)
}

/// Control heights on the 20 / 24 / 32 scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    pub const fn height(self) -> f32 {
        match self {
            Self::Small => 20.0,
            Self::Medium => 24.0,
            Self::Large => 32.0,
        }
    }

    const fn font(self) -> f32 {
        match self {
            Self::Small => 12.0,
            Self::Medium => 13.0,
            Self::Large => 13.0,
        }
    }

    const fn pad(self) -> f32 {
        match self {
            Self::Small => 8.0,
            Self::Medium => 12.0,
            Self::Large => 16.0,
        }
    }

    pub(crate) const fn radius(self) -> u8 {
        match self {
            Self::Small | Self::Medium | Self::Large => radius::SM,
        }
    }

    const fn icon(self) -> f32 {
        match self {
            Self::Small => 11.0,
            Self::Medium => 13.0,
            Self::Large => 14.0,
        }
    }
}

/// Visual weight of a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// How a toggle shows its on state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStyle {
    /// Solid role-colored fill (record armed, mute, solo, loop).
    Solid,
    /// Tinted fill with role-colored text, for "normal" on states such as input
    /// monitoring, so a column of them doesn't shout.
    Tint,
}

/// Vector icons painted at any size (no icon font needed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Stop,
    Record,
    Loop,
    Metronome,
    Plus,
    Minus,
    ChevronUp,
    ChevronDown,
    Close,
    Fit,
    #[allow(dead_code)] // Part of the icon set; kept available for help affordances.
    Help,
    Window,
    Alert,
    /// Speaker: input monitoring.
    Monitor,
    /// Breakpoint curve: automation lanes.
    Automation,
    /// Magnifying glass: command palette and parameter filters.
    Search,
    Undo,
    Redo,
    #[allow(dead_code)] // Part of the icon set; not drawn anywhere yet.
    Check,
    Music,
    #[allow(dead_code)] // Part of the icon set; kept available for audio input headers.
    Mic,
    /// Vertical 3-dot overflow menu (`⋮`).
    MoreVert,
    /// Left-sidebar panel: Track Inspector toggle.
    Sliders,
    /// Mini piano keys: Keyboard panel toggle.
    Piano,
}

/// A themed button, toggle, or icon button.
#[must_use = "add it with `ui.add(...)`"]
pub struct Button {
    text: String,
    icon: Option<Icon>,
    icon_color: Option<Color32>,
    leading_dot: Option<Color32>,
    kind: Kind,
    size: Size,
    min_width: f32,
    pill: bool,
    toggle: Option<(bool, Color32, OnStyle)>,
    /// Play↔pause morph amount for [`Icon::Play`] (0 = play, 1 = pause).
    morph: Option<f32>,
    /// 0..=1 glow added on top of the fill (recording pulse, count-in beat).
    glow: f32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
    chevron: bool,
    corners: Option<CornerRadius>,
    fixed_width: Option<f32>,
}

impl Button {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            icon_color: None,
            leading_dot: None,
            kind: Kind::Secondary,
            size: Size::Medium,
            min_width: 0.0,
            pill: false,
            toggle: None,
            morph: None,
            glow: 0.0,
            tooltip: None,
            accessible_label: None,
            chevron: false,
            corners: None,
            fixed_width: None,
        }
    }

    /// Icon-only button (give it a tooltip for its name).
    pub fn icon(icon: Icon) -> Self {
        Self::new("").with_icon(icon)
    }

    pub fn primary(text: impl Into<String>) -> Self {
        Self::new(text).kind(Kind::Primary)
    }

    pub fn danger(text: impl Into<String>) -> Self {
        Self::new(text).kind(Kind::Danger)
    }

    pub fn toggled(mut self, on: bool, color: Color32, style: OnStyle) -> Self {
        self.toggle = Some((on, color, style));
        self
    }

    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Overrides the icon's color while the button is enabled (e.g., idle red record dot).
    pub fn icon_color(mut self, color: Color32) -> Self {
        self.icon_color = Some(color);
        self
    }

    /// Draws a small status light before the label (e.g., audio online/offline chip).
    pub fn leading_dot(mut self, color: Color32) -> Self {
        self.leading_dot = Some(color);
        self
    }

    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn small(self) -> Self {
        self.size(Size::Small)
    }

    pub fn large(self) -> Self {
        self.size(Size::Large)
    }

    pub fn pill(mut self) -> Self {
        self.pill = true;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub fn morph(mut self, amount: f32) -> Self {
        self.morph = Some(amount.clamp(0.0, 1.0));
        self
    }

    pub fn glow(mut self, amount: f32) -> Self {
        self.glow = amount.clamp(0.0, 1.0);
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }

    /// Overrides the corner radii (joined split buttons square their inner edges).
    pub fn corners(mut self, corners: CornerRadius) -> Self {
        self.corners = Some(corners);
        self
    }

    /// Exact width, even narrower than the height (split-button chevrons).
    pub fn fixed_width(mut self, width: f32) -> Self {
        self.fixed_width = Some(width);
        self
    }

    /// Adds a ▾ chevron (for buttons that open a menu).
    pub fn menu(mut self) -> Self {
        self.chevron = true;
        self
    }
}

/// Mixes two colors in gamma space (`t = 0` → `a`).
/// `color` moved `t` of the way toward white (highlights, flashes, glints).
pub fn lighten(color: Color32, t: f32) -> Color32 {
    mix(color, Color32::WHITE, t)
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// Relative luminance (WCAG).
fn luminance(c: Color32) -> f32 {
    let ch = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
}

/// Readable text color for a fill: white or near-black, whichever contrasts more.
pub fn text_on(fill: Color32) -> Color32 {
    let l = luminance(fill);
    let on_white = 1.05 / (l + 0.05);
    let on_dark = (l + 0.05) / (luminance(palette::TEXT_ON_LIGHT) + 0.05);
    if on_dark > on_white {
        palette::TEXT_ON_LIGHT
    } else {
        Color32::WHITE
    }
}

struct Look {
    fill: Color32,
    border: Color32,
    text: Color32,
}

impl Button {
    fn look(&self, enabled: bool, hover: f32, press: f32) -> Look {
        use palette::*;
        let rest = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: color,
                border: color,
                text: text_on(color),
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: if color == role::ACCENT {
                    role::PRIMARY_CONTAINER
                } else {
                    mix(BG2, color, 0.22)
                },
                border: Color32::TRANSPARENT,
                text: if color == role::ACCENT {
                    role::ON_PRIMARY_CONTAINER
                } else {
                    mix(TEXT, color, 0.45)
                },
            },
            (Some((false, _, _)), _) | (None, Kind::Secondary) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: TEXT,
            },
            (None, Kind::Primary) => Look {
                fill: role::ACCENT,
                border: role::ACCENT,
                text: role::ON_PRIMARY,
            },
            (None, Kind::Ghost) => Look {
                fill: Color32::TRANSPARENT,
                border: Color32::TRANSPARENT,
                text: TEXT_MUTED,
            },
            (None, Kind::Danger) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: role::ON_DANGER_CONTAINER,
            },
        };
        if !enabled {
            // Material 3 disabled tokens: a quiet BG3 wash with muted-but-readable ink,
            // never the filled primary's dark ink blended toward the dark panel. A
            // latched Solid toggle keeps a dimmed tint of its own hue so its state
            // stays legible; everything else reads as a plain disabled control.
            if let Some((true, color, OnStyle::Solid)) = self.toggle {
                let fill = mix(color, BG1, 0.5);
                return Look {
                    fill,
                    border: fill,
                    text: text_on(fill),
                };
            }
            return Look {
                fill: if rest.fill == Color32::TRANSPARENT {
                    rest.fill
                } else {
                    BG3
                },
                border: Color32::TRANSPARENT,
                text: TEXT_FAINT,
            };
        }
        let hovered = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: mix(
                    color,
                    if rest.text == Color32::WHITE {
                        BG1
                    } else {
                        Color32::WHITE
                    },
                    0.12,
                ),
                border: mix(color, Color32::WHITE, 0.28),
                text: rest.text,
            },
            (None, Kind::Primary) => Look {
                fill: mix(role::ACCENT, Color32::WHITE, 0.14),
                border: role::ACCENT_HOVER,
                text: role::ON_PRIMARY,
            },
            (None, Kind::Danger) => Look {
                fill: mix(role::DANGER, BG1, 0.18),
                border: role::DANGER,
                text: Color32::WHITE,
            },
            (None, Kind::Ghost) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: TEXT,
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: mix(rest.fill, BG4, 0.55),
                border: mix(Color32::TRANSPARENT, color, 0.45),
                text: Color32::WHITE,
            },
            _ => Look {
                fill: mix(rest.fill, BG4, 0.85),
                border: BORDER,
                text: Color32::WHITE,
            },
        };
        let mut look = Look {
            fill: mix(rest.fill, hovered.fill, hover),
            border: mix(rest.border, hovered.border, hover),
            text: mix(rest.text, hovered.text, hover),
        };
        // Material tonal state layer on press (no geometry shrink).
        let press_darkening = if luminance(look.text) < 0.2 {
            0.08
        } else {
            0.22
        };
        look.fill = mix(look.fill, BG1, press_darkening * press);
        look
    }
}

impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        let size = self.size;
        let font = FontId::new(
            size.font(),
            if self.kind == Kind::Ghost && self.toggle.is_none() {
                FontFamily::Proportional
            } else {
                medium()
            },
        );
        let galley = (!self.text.is_empty()).then(|| {
            ui.painter()
                .layout_no_wrap(self.text.clone(), font, Color32::PLACEHOLDER)
        });
        let dot_w = if self.leading_dot.is_some() { 8.0 } else { 0.0 };
        let icon_w = if self.icon.is_some() {
            size.icon()
        } else {
            0.0
        };
        let gap = 6.0;
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let mut content_w = dot_w + icon_w + text_w;
        if self.leading_dot.is_some() && (self.icon.is_some() || galley.is_some()) {
            content_w += gap;
        }
        if self.icon.is_some() && galley.is_some() {
            content_w += gap;
        }
        if self.chevron {
            content_w += gap + 7.0;
        }
        let icon_only = galley.is_none() && self.icon.is_some() && self.leading_dot.is_none();
        let width = if let Some(width) = self.fixed_width {
            width
        } else if icon_only {
            size.height().max(self.min_width)
        } else {
            (content_w + 2.0 * size.pad()).max(self.min_width)
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, size.height()), Sense::click());
        let enabled = ui.is_enabled();
        let label = self.accessible_label.as_deref().unwrap_or_else(|| {
            if self.text.is_empty() {
                self.tooltip.as_deref().unwrap_or_default()
            } else {
                &self.text
            }
        });
        let toggled = self.toggle.map(|(on, _, _)| on);
        response.widget_info(|| match toggled {
            Some(on) => egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label),
            None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, label),
        });

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let hover = ctx.animate_bool_with_time_and_easing(
                response.id.with("hover"),
                response.hovered() && enabled,
                0.09,
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                0.06,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                0.10,
            );
            let look = self.look(enabled, hover, press);
            let radius = self.corners.unwrap_or(CornerRadius::same(if self.pill {
                (size.height() * 0.5).round() as u8
            } else {
                size.radius()
            }));
            let painter = ui.painter();
            painter.rect(
                rect,
                radius,
                look.fill,
                if look.border == Color32::TRANSPARENT {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, look.border)
                },
                StrokeKind::Inside,
            );
            if self.glow > 0.0 {
                let glow_color = self.toggle.map_or(role::ACCENT, |(_, color, _)| color);
                let glow = mix(glow_color, Color32::WHITE, 0.6).gamma_multiply(self.glow);
                painter.rect_stroke(rect, radius, Stroke::new(2.0, glow), StrokeKind::Inside);
            }
            if focus > 0.0 {
                painter.rect_stroke(
                    rect.expand(2.0),
                    CornerRadius::same(radius.nw.saturating_add(2)),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }

            let mut x = rect.center().x - content_w / 2.0;
            let cy = rect.center().y;
            if let Some(dot) = self.leading_dot {
                let center = pos2(x + dot_w / 2.0, cy);
                let dot_color = if enabled {
                    dot
                } else {
                    mix(dot, palette::BG1, 0.55)
                };
                painter.circle_filled(center, 4.5, dot_color.gamma_multiply(0.26));
                painter.circle_filled(center, 2.8, dot_color);
                x += dot_w + gap;
            }
            if let Some(icon) = self.icon {
                let center = pos2(x + icon_w / 2.0, cy);
                let tint = if enabled {
                    self.icon_color.unwrap_or(look.text)
                } else {
                    look.text
                };
                // The glyph (never the button) squeezes while held and springs back
                // past its rest size once on release.
                let squeeze = crate::motion::spring(
                    ctx,
                    response.id.with("icon_press"),
                    if response.is_pointer_button_down_on() && enabled {
                        1.0
                    } else {
                        0.0
                    },
                    crate::motion::Spring::PRESS,
                );
                let glyph_w = icon_w * (1.0 - 0.14 * squeeze);
                match (icon, self.morph) {
                    (Icon::Play, Some(t)) => paint_play_pause(painter, center, glyph_w, tint, t),
                    _ => paint_icon(painter, icon, center, glyph_w, tint),
                }
                x += icon_w + if galley.is_some() { gap } else { 0.0 };
            }
            if let Some(galley) = galley {
                let pos = pos2(x, cy - galley.size().y / 2.0);
                x += galley.size().x;
                painter.galley(pos, galley, look.text);
            }
            if self.chevron {
                paint_icon(
                    painter,
                    Icon::ChevronDown,
                    pos2(x + gap + 3.5, cy),
                    7.0,
                    mix(look.text, look.fill, 0.25),
                );
            }
        }

        let mut response = response;
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        response
    }
}

fn emath_ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t) * (1.0 - t)
}

/// Material 3–style tonal card container for inspector sections, dialog groups, and empty states.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    card_with_margin(ui, Margin::same(12), add)
}

pub fn card_with_margin<R>(
    ui: &mut Ui,
    margin: Margin,
    add: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(palette::CARD)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(margin)
        // A Frame lays out with its parent's layout; cards are vertical
        // stacks even inside a horizontal row (the Devices chain), or
        // their contents squeeze into one overlapping line.
        .show(ui, |ui| ui.vertical(add).inner)
}

/// Subtle vertical divider line inside horizontal toolbars and LCD clusters.
pub fn divider_v(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, palette::DIVIDER);
}

/// Pill-shaped search input with a leading magnifying glass and trailing clear (`×`) button.
pub fn search_field(ui: &mut Ui, id_salt: &str, query: &mut String, hint: &str) -> Response {
    let mut cleared = false;
    let mut edit_resp = None;
    egui::Frame::new()
        .fill(palette::BG0)
        .stroke(Stroke::new(1.0, palette::BORDER))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (icon_rect, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                paint_icon(
                    ui.painter(),
                    Icon::Search,
                    icon_rect.center(),
                    12.0,
                    palette::TEXT_FAINT,
                );
                let clear_w = if query.is_empty() { 0.0 } else { 22.0 };
                let field_w = (ui.available_width() - clear_w).max(60.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(query)
                        .id_salt(id_salt)
                        .hint_text(hint)
                        .frame(egui::Frame::NONE)
                        .desired_width(field_w),
                );
                if !query.is_empty()
                    && ui
                        .add(
                            Button::icon(Icon::Close)
                                .small()
                                .kind(Kind::Ghost)
                                .tooltip("Clear search"),
                        )
                        .clicked()
                {
                    query.clear();
                    cleared = true;
                }
                edit_resp = Some(resp);
            });
        });
    let mut resp = edit_resp.expect("search field always creates TextEdit");
    if cleared {
        resp.mark_changed();
        resp.request_focus();
    }
    resp
}

/// Google Workspace–style rounded search trigger pill for the header bar (`Search commands…`).
/// Shrinks cleanly to an icon-only search button when `width < 64.0`.
pub fn search_trigger(ui: &mut Ui, placeholder: &str, shortcut: &str, width: f32) -> Response {
    let compact = width < 64.0;
    let w = if compact {
        Size::Medium.height()
    } else {
        width
    };
    let (rect, response) = ui.allocate_exact_size(vec2(w, Size::Medium.height()), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!("{placeholder} ({shortcut})"),
        )
    });
    if ui.is_rect_visible(rect) {
        let ctx = ui.ctx();
        let hover = ctx.animate_bool_with_time_and_easing(
            response.id.with("hover"),
            response.hovered(),
            0.09,
            emath_ease_out,
        );
        let focus =
            ctx.animate_bool_with_time(response.id.with("focus"), response.has_focus(), 0.10);
        let fill = if compact {
            mix(Color32::TRANSPARENT, palette::BG3, hover)
        } else {
            mix(palette::BG0, palette::BG2, hover)
        };
        let border = if compact {
            Color32::TRANSPARENT
        } else {
            mix(palette::DIVIDER, palette::BORDER, hover)
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(if compact { radius::SM } else { radius::MD }),
            fill,
            if border == Color32::TRANSPARENT {
                Stroke::NONE
            } else {
                Stroke::new(1.0, border)
            },
            StrokeKind::Inside,
        );
        if focus > 0.0 {
            painter.rect_stroke(
                rect.expand(2.0),
                CornerRadius::same(if compact {
                    radius::SM + 2
                } else {
                    radius::MD + 2
                }),
                Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                StrokeKind::Inside,
            );
        }
        if compact {
            paint_icon(
                painter,
                Icon::Search,
                rect.center(),
                Size::Medium.icon(),
                mix(palette::TEXT_MUTED, palette::TEXT, hover),
            );
        } else {
            paint_icon(
                painter,
                Icon::Search,
                pos2(rect.left() + 14.0, rect.center().y),
                12.0,
                mix(palette::TEXT_FAINT, palette::TEXT_MUTED, hover),
            );
            let show_placeholder = width >= 140.0;
            if show_placeholder {
                painter.text(
                    pos2(rect.left() + 26.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    placeholder,
                    typography::label_regular(),
                    mix(palette::TEXT_FAINT, palette::TEXT_MUTED, hover),
                );
            }
            if !shortcut.is_empty() && width >= 92.0 {
                let galley = painter.layout_no_wrap(
                    shortcut.to_owned(),
                    typography::micro_mono(),
                    palette::TEXT_FAINT,
                );
                let pill = Rect::from_min_size(
                    pos2(rect.right() - galley.size().x - 14.0, rect.center().y - 8.0),
                    vec2(galley.size().x + 8.0, 16.0),
                );
                painter.rect_filled(pill, CornerRadius::same(radius::XS), palette::BG2);
                painter.galley(
                    pill.center() - galley.size() / 2.0,
                    galley,
                    palette::TEXT_FAINT,
                );
            }
        }
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// Compact keyboard shortcut keycap chip (`Ctrl+K`, `Space`, `F1`).
pub fn keycap(ui: &mut Ui, text: &str) {
    if text.is_empty() {
        return;
    }
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        typography::micro_mono(),
        palette::TEXT_MUTED,
    );
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 10.0, 18.0), Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(radius::XS),
        palette::BG0,
        Stroke::new(1.0, palette::DIVIDER),
        StrokeKind::Inside,
    );
    painter.galley(
        rect.center() - galley.size() / 2.0,
        galley,
        palette::TEXT_MUTED,
    );
}

/// Compact tonal status pill (`MIDI`, `MIC`, `AUTO`, `RETURN`).
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), typography::micro(), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 18.0), Sense::hover());
    let fill = mix(palette::BG2, color, 0.22);
    let ink = mix(palette::TEXT, color, 0.35);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(9), fill);
    painter.galley(rect.center() - galley.size() / 2.0, galley, ink);
    resp
}

/// Segmented control: one frame, equal-height segments, animated M3 tonal sliding indicator.
/// Returns `true` when the value changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    size: Size,
) -> bool {
    segmented_with_tips(ui, id_salt, value, options, &[], size)
}

/// Width [`segmented`] will take for these labels, for centering it before drawing.
pub fn segmented_width(ui: &Ui, labels: &[&str], size: Size) -> f32 {
    let font = FontId::new(size.font(), semibold());
    let pad = (size.pad() - 2.0).max(6.0);
    labels
        .iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), font.clone(), Color32::PLACEHOLDER)
                .size()
                .x
                + 2.0 * pad
        })
        .sum::<f32>()
        + 4.0
}

/// [`segmented`] with a hover tooltip per option (`tips[i]` for `options[i]`).
pub fn segmented_with_tips<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    tips: &[&str],
    size: Size,
) -> bool {
    let font = FontId::new(size.font(), semibold());
    let galleys: Vec<_> = options
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), font.clone(), Color32::PLACEHOLDER)
        })
        .collect();
    let pad = (size.pad() - 2.0).max(6.0);
    let seg_w: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * pad).collect();
    let total: f32 = seg_w.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, size.height()), Sense::hover());
    let painter = ui.painter_at(rect.expand(2.0));
    let radius = CornerRadius::same(size.radius());
    painter.rect_filled(rect, radius, palette::BG0);

    let base_id = ui.scope_id().with(("segmented", id_salt));
    let mut seg_rects = Vec::with_capacity(options.len());
    let mut x = rect.left() + 2.0;
    for w in &seg_w {
        seg_rects.push(Rect::from_min_size(
            pos2(x, rect.top() + 2.0),
            vec2(*w, rect.height() - 4.0),
        ));
        x += *w;
    }

    // Resolve the click before painting anything, so every label and the indicator
    // agree on one selection in the frame the click lands.
    let mut changed = false;
    let mut responses = Vec::with_capacity(options.len());
    for (index, ((option, _), seg)) in options.iter().zip(&seg_rects).enumerate() {
        let mut response = ui.interact(*seg, base_id.with(index), Sense::click());
        if let Some(tip) = tips.get(index).filter(|tip| !tip.is_empty()) {
            response = response.on_hover_text(*tip);
        }
        if response.clicked() && *value != *option {
            *value = *option;
            changed = true;
        }
        responses.push(response);
    }
    for (response, (option, label)) in responses.iter().zip(options) {
        let selected = *value == *option;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, *label)
        });
    }

    // The indicator's two edges are springs: the edge in the direction of travel
    // leads and the other catches up, so the pill stretches toward the new label
    // and settles into it. A click mid-slide turns it around with its momentum.
    let seg_radius = CornerRadius::same(radius::XS);
    let selected_index = options.iter().position(|(opt, _)| *opt == *value);
    let mut indicator_span = None;
    if let Some(sel_idx) = selected_index {
        let ctx = ui.ctx();
        let target = seg_rects[sel_idx];
        let (target_l, target_r) = (target.left() - rect.left(), target.right() - rect.left());
        let dir_id = base_id.with("slide_dir");
        let (last_idx, dir) = ctx
            .data(|d| d.get_temp::<(usize, f32)>(dir_id))
            .unwrap_or((sel_idx, 0.0));
        let dir = if sel_idx == last_idx {
            dir
        } else if sel_idx > last_idx {
            1.0
        } else {
            -1.0
        };
        ctx.data_mut(|d| d.insert_temp(dir_id, (sel_idx, dir)));
        let (left_spring, right_spring) = if dir > 0.0 {
            (crate::motion::Spring::TRAIL, crate::motion::Spring::LEAD)
        } else {
            (crate::motion::Spring::LEAD, crate::motion::Spring::TRAIL)
        };
        let max_x = rect.width() - 2.0;
        let l = crate::motion::spring(ctx, base_id.with("edge_l"), target_l, left_spring)
            .clamp(2.0, max_x);
        let r = crate::motion::spring(ctx, base_id.with("edge_r"), target_r, right_spring)
            .clamp(l + 4.0, max_x.max(l + 4.0));
        let indicator = Rect::from_min_max(
            pos2(rect.left() + l, rect.top() + 2.0),
            pos2(rect.left() + r, rect.bottom() - 2.0),
        );
        painter.rect_filled(indicator, seg_radius, role::PRIMARY_CONTAINER);
        indicator_span = Some((indicator.left(), indicator.right()));
    }

    for ((seg, galley), (response, (option, _))) in seg_rects
        .iter()
        .zip(galleys)
        .zip(responses.iter().zip(options))
    {
        let selected = *value == *option;
        let hover = ui.ctx().animate_bool_with_time(
            response.id.with("hover"),
            response.hovered() && !selected,
            crate::motion::duration(ui.ctx(), 0.09),
        );
        if !selected && hover > 0.0 {
            painter.rect_filled(
                *seg,
                seg_radius,
                mix(Color32::TRANSPARENT, palette::BG3, hover),
            );
        }
        let focus = ui.ctx().animate_bool_with_time(
            response.id.with("focus"),
            response.has_focus(),
            crate::motion::duration(ui.ctx(), 0.10),
        );
        if focus > 0.0 {
            painter.rect_stroke(
                *seg,
                seg_radius,
                Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                StrokeKind::Inside,
            );
        }
        // Labels light exactly where the indicator covers them, so the color edge
        // travels across the letters with the pill.
        let pos = seg.center() - galley.size() / 2.0;
        let text_rect = Rect::from_min_size(pos, galley.size());
        let lit_rect = indicator_span.map_or(Rect::NOTHING, |(l, r)| {
            Rect::from_x_y_ranges(l..=r, text_rect.y_range()).intersect(text_rect)
        });
        let unlit = mix(palette::TEXT_MUTED, palette::TEXT, hover);
        if lit_rect.width() <= 0.5 {
            painter.galley(pos, galley.clone(), unlit);
        } else {
            // The uncovered parts on either side of the pill.
            for x in [
                text_rect.left()..=lit_rect.left(),
                lit_rect.right()..=text_rect.right(),
            ] {
                if x.end() - x.start() > 0.5 {
                    painter
                        .with_clip_rect(
                            Rect::from_x_y_ranges(x, text_rect.y_range())
                                .intersect(painter.clip_rect()),
                        )
                        .galley(pos, galley.clone(), unlit);
                }
            }
        }
        if lit_rect.width() > 0.5 {
            painter
                .with_clip_rect(lit_rect.intersect(painter.clip_rect()))
                .galley(pos, galley, role::ON_PRIMARY_CONTAINER);
        }
        if response.hovered() && !selected {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    changed
}

/// Material 3 Switch (`34×18` pill track + animated circular thumb).
#[must_use = "add it with `ui.add(...)`"]
pub struct Switch<'a> {
    on: &'a mut bool,
    text: String,
    color: Color32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
}

impl<'a> Switch<'a> {
    pub fn new(on: &'a mut bool) -> Self {
        Self {
            on,
            text: String::new(),
            color: role::ACCENT,
            tooltip: None,
            accessible_label: None,
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn color(mut self, color: Color32) -> Self {
        self.color = color;
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }
}

impl Widget for Switch<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const TRACK: Vec2 = vec2(34.0, 18.0);
        let galley = (!self.text.is_empty()).then(|| {
            ui.painter()
                .layout_no_wrap(self.text.clone(), typography::body(), Color32::PLACEHOLDER)
        });
        let gap = if galley.is_some() { 8.0 } else { 0.0 };
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let height = TRACK.y.max(galley.as_ref().map_or(0.0, |g| g.size().y));
        let (rect, mut response) =
            ui.allocate_exact_size(vec2(TRACK.x + gap + text_w, height), Sense::click());
        let enabled = ui.is_enabled();
        if enabled && response.clicked() {
            *self.on = !*self.on;
            response.mark_changed();
        }
        let label = self.accessible_label.as_deref().unwrap_or_else(|| {
            if self.text.is_empty() {
                self.tooltip.as_deref().unwrap_or("Toggle")
            } else {
                &self.text
            }
        });
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Switch, enabled, *self.on, label)
        });

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let anim = ctx.animate_bool_with_time_and_easing(
                response.id.with("switch"),
                *self.on,
                crate::motion::duration(ctx, 0.12),
                emath_ease_out,
            );
            let hover = ctx.animate_bool_with_time(
                response.id.with("hover"),
                enabled && response.hovered(),
                0.09,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                0.10,
            );
            let track_rect =
                Rect::from_min_size(pos2(rect.left(), rect.center().y - TRACK.y * 0.5), TRACK);
            let on_track = if enabled {
                mix(self.color, Color32::WHITE, 0.08 * hover)
            } else {
                mix(self.color, palette::BG1, 0.55)
            };
            let off_track = if enabled {
                mix(palette::BG3, palette::BG4, hover)
            } else {
                mix(palette::BG3, palette::BG1, 0.5)
            };
            let track_fill = mix(off_track, on_track, anim);
            let off_stroke = mix(palette::BORDER, palette::BORDER_STRONG, hover);
            let stroke_alpha = 1.0 - anim;
            let painter = ui.painter();
            painter.rect(
                track_rect,
                CornerRadius::same(9),
                track_fill,
                if stroke_alpha > 0.01 {
                    Stroke::new(1.0, off_stroke.gamma_multiply(stroke_alpha))
                } else {
                    Stroke::NONE
                },
                StrokeKind::Inside,
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    track_rect.expand(2.0),
                    CornerRadius::same(11),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            let thumb_x = egui::lerp((track_rect.left() + 9.0)..=(track_rect.right() - 9.0), anim);
            let thumb_r = egui::lerp(5.2..=6.5, anim) + 0.5 * hover;
            let on_thumb = if self.color == role::ACCENT {
                role::ON_PRIMARY
            } else {
                text_on(self.color)
            };
            let off_thumb = mix(palette::TEXT_MUTED, palette::TEXT, hover);
            let thumb_fill = if enabled {
                mix(off_thumb, on_thumb, anim)
            } else {
                mix(palette::TEXT_FAINT, palette::BG1, 0.45)
            };
            painter.circle_filled(pos2(thumb_x, track_rect.center().y), thumb_r, thumb_fill);
            if let Some(galley) = galley {
                let text_color = if enabled {
                    mix(palette::TEXT_MUTED, palette::TEXT, 0.4 + 0.6 * anim)
                } else {
                    palette::TEXT_FAINT
                };
                painter.galley(
                    pos2(
                        track_rect.right() + gap,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    text_color,
                );
            }
        }
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        response
    }
}

/// Material 3 Dropdown button + popup menu, styled identically to [`Button::menu`].
#[must_use = "call `.show(ui, ...)`"]
pub struct Dropdown {
    id_salt: egui::IdSalt,
    selected_text: String,
    size: Size,
    width: Option<f32>,
    min_width: f32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
}

impl Dropdown {
    pub fn new(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        selected_text: impl Into<String>,
    ) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            selected_text: selected_text.into(),
            size: Size::Medium,
            width: None,
            min_width: 0.0,
            tooltip: None,
            accessible_label: None,
        }
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn small(self) -> Self {
        self.size(Size::Small)
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    #[allow(dead_code)]
    pub fn min_width(mut self, min_width: f32) -> Self {
        self.min_width = min_width;
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    #[allow(dead_code)]
    pub fn accessible_label(mut self, text: impl Into<String>) -> Self {
        self.accessible_label = Some(text.into());
        self
    }

    pub fn show<R>(self, ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> (Response, Option<R>) {
        let size = self.size;
        let font = FontId::new(size.font(), medium());
        let gap = 6.0;
        let chevron_w = 7.0;
        let width = if let Some(w) = self.width {
            w.max(36.0)
        } else {
            let g = ui.painter().layout_no_wrap(
                self.selected_text.clone(),
                font.clone(),
                Color32::PLACEHOLDER,
            );
            (g.size().x + gap + chevron_w + 2.0 * size.pad()).max(self.min_width)
        };
        let (rect, _) = ui.allocate_exact_size(vec2(width, size.height()), Sense::hover());
        let id = ui.scope_id().with(("dropdown", self.id_salt));
        let mut response = ui.interact(rect, id, Sense::click());
        let enabled = ui.is_enabled();
        let label = self
            .accessible_label
            .as_deref()
            .unwrap_or(&self.selected_text);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, enabled, label));

        if ui.is_rect_visible(rect) {
            let ctx = ui.ctx();
            let hover = ctx.animate_bool_with_time_and_easing(
                response.id.with("hover"),
                response.hovered() && enabled,
                0.09,
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                0.06,
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                0.10,
            );
            let look = Button::new("")
                .kind(Kind::Secondary)
                .look(enabled, hover, press);
            let radius = CornerRadius::same(size.radius());
            let painter = ui.painter();
            painter.rect(
                rect,
                radius,
                look.fill,
                if look.border == Color32::TRANSPARENT {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, look.border)
                },
                StrokeKind::Inside,
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    rect.expand(2.0),
                    CornerRadius::same(radius.nw.saturating_add(2)),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            let max_text_w = (rect.width() - 2.0 * size.pad() - gap - chevron_w).max(12.0);
            let mut job = egui::text::LayoutJob::single_section(
                self.selected_text.clone(),
                egui::TextFormat::simple(font, look.text),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(max_text_w);
            let galley = painter.layout_job(job);
            let cy = rect.center().y;
            let text_x = if self.width.is_some() {
                rect.left() + size.pad()
            } else {
                let content_w = galley.size().x + gap + chevron_w;
                rect.center().x - content_w * 0.5
            };
            painter.galley(pos2(text_x, cy - galley.size().y * 0.5), galley, look.text);
            let chevron_pos_x = rect.right() - size.pad() - 3.5;
            paint_icon(
                painter,
                Icon::ChevronDown,
                pos2(chevron_pos_x, cy),
                7.0,
                mix(look.text, look.fill, 0.25),
            );
        }
        if let Some(tip) = self.tooltip {
            response = response.on_hover_text(tip);
        }
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let inner = egui::Popup::menu(&response)
            .show(|ui| {
                ui.set_min_width(rect.width().max(110.0));
                content(ui)
            })
            .map(|inner| inner.inner);
        (response, inner)
    }
}

/// Clean Material 3 dialog sheet frame (`BG2`, `16 px` radius, `16 px` padding).
pub fn dialog_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(palette::BG2)
        .stroke(Stroke::new(1.0, palette::DIVIDER))
        .corner_radius(CornerRadius::same(radius::LG))
        .shadow(SHADOW_ELEVATED)
        .inner_margin(Margin::same(16))
}

/// Borderless Material 3 dialog header bar: 15 pt title on left, optional badge, Ghost Close on right.
/// Returns `true` when closed via the Close button.
pub fn dialog_header(
    ui: &mut Ui,
    title: &str,
    status_badge: Option<(&str, Color32)>,
    open: &mut bool,
) -> bool {
    let mut closed = false;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title)
                .family(semibold())
                .size(15.0)
                .color(palette::TEXT),
        );
        if let Some((text, color)) = status_badge {
            ui.add_space(4.0);
            badge(ui, text, color);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    Button::icon(Icon::Close)
                        .kind(Kind::Ghost)
                        .tooltip("Close (Esc)")
                        .accessible_label(format!("Close {title}")),
                )
                .clicked()
            {
                *open = false;
                closed = true;
            }
        });
    });
    ui.add_space(8.0);
    closed
}

/// Determinate Material 3 linear progress bar (`4 px` rounded track, animated primary fill).
pub fn linear_progress(ui: &mut Ui, fraction: f32) {
    let width = ui.available_width().max(48.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let clamped = fraction.clamp(0.0, 1.0);
        let animated = ui.ctx().animate_value_with_time(
            ui.scope_id().with("linear_progress"),
            clamped,
            crate::motion::duration(ui.ctx(), 0.16),
        );
        let painter = ui.painter();
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
        painter.rect_filled(track, CornerRadius::same(radius::XS), palette::BG0);
        let fill_w = (track.width() * animated).max(if animated > 0.0 { 4.0 } else { 0.0 });
        if fill_w > 0.0 {
            let fill = Rect::from_min_size(track.left_top(), vec2(fill_w, track.height()));
            painter.rect_filled(fill, CornerRadius::same(radius::XS), role::ACCENT);
        }
    }
}

/// A themed button that opens a dropdown menu (adds a ▾ chevron).
pub fn menu_button<R>(
    ui: &mut Ui,
    button: Button,
    content: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<R>) {
    let response = ui.add(button.menu());
    let inner = egui::Popup::menu(&response)
        .show(content)
        .map(|inner| inner.inner);
    (response, inner)
}

/// A right-aligned button row (dialog footer) that only takes its own height.
pub fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        vec2(width, Size::Large.height()),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    );
}

/// Small status light.
pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 5.0, color.gamma_multiply(0.25));
    painter.circle_filled(rect.center(), 3.0, color);
}

/// Shared caption column width across Inspector and Settings rails.
pub const CAPTION_WIDTH: f32 = 72.0;

/// Muted caption placed before a control ("Snap", "Range", …).
pub fn caption(ui: &mut Ui, text: &str) -> Response {
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .color(palette::TEXT_MUTED),
    )
}

/// Caption in a fixed-width column so a stack of rows lines up on a single 72 px rail.
pub fn caption_fixed(ui: &mut Ui, text: &str) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(CAPTION_WIDTH, Size::Small.height()), Sense::hover());
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(typography::label_regular(), palette::TEXT_MUTED),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(CAPTION_WIDTH - 4.0);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        palette::TEXT_MUTED,
    );
}

/// How a parameter's value is shown and typed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unit {
    /// `0..=1` shown as a percentage.
    Percent,
    /// Seconds, shown as ms below one second.
    Seconds,
    /// Hertz, shown as kHz from 1000.
    Hertz,
}

/// Width of every parameter value box, so rows line up.
pub const VALUE_WIDTH: f32 = 64.0;

pub fn format_unit(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Percent => format!("{:.0} %", value * 100.0),
        Unit::Seconds if value < 0.01 => format!("{:.1} ms", value * 1000.0),
        Unit::Seconds if value < 1.0 => format!("{:.0} ms", value * 1000.0),
        Unit::Seconds => format!("{value:.2} s"),
        Unit::Hertz if value < 1000.0 => format!("{value:.0} Hz"),
        Unit::Hertz => format!("{:.1} kHz", value / 1000.0),
    }
}

/// Reads a typed value: "65" or "65 %"; "8 ms", "1.2 s", or a bare number (ms above 5,
/// otherwise seconds); "800", "800 Hz", "8k", or "8 kHz".
pub fn parse_unit(text: &str, unit: Unit) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    let number = |t: &str| t.trim().parse::<f64>().ok();
    match unit {
        Unit::Percent => number(text.trim_end_matches('%')).map(|v| v / 100.0),
        Unit::Seconds => {
            if let Some(ms) = text.strip_suffix("ms") {
                number(ms).map(|v| v / 1000.0)
            } else if let Some(s) = text.strip_suffix('s') {
                number(s)
            } else {
                number(&text).map(|v| if v > 5.0 { v / 1000.0 } else { v })
            }
        }
        Unit::Hertz => {
            let text = text.trim_end_matches("hz").trim();
            match text.strip_suffix('k') {
                Some(khz) => number(khz).map(|v| v * 1000.0),
                None => number(text),
            }
        }
    }
}

/// A parameter row: caption, slider, optional double-click reset, and a fixed-width value box.
pub fn param_with_reset(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: Unit,
    logarithmic: bool,
    reset: Option<f32>,
) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, label);
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_WIDTH - 2.0 * gap).max(48.0);
        let (lo, hi) = (*range.start(), *range.end());
        let slider_width = ui.spacing().slider_width;
        let mut s = Slider::new(value, range.clone())
            .logarithmic(logarithmic)
            .width(slider_width)
            .label(label);
        if let Some(default) = reset {
            s = s.reset(default);
        }
        let slider = ui.add(s);
        let field = value_box_sized(
            ui,
            vec2(VALUE_WIDTH, ui.spacing().interact_size.y),
            egui::DragValue::new(value)
                .range(range)
                .speed(f64::from(hi - lo) / 300.0)
                .custom_formatter(move |v, _| format_unit(v, unit))
                .custom_parser(move |t| parse_unit(t, unit)),
        );
        slider.union(field)
    })
    .inner
}

/// A captioned parameter row without an explicit reset point.
pub fn param(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: Unit,
    logarithmic: bool,
) -> Response {
    param_with_reset(ui, label, value, range, unit, logarithmic, None)
}

/// One caption plus an arbitrary widget on the same row.
pub fn labeled(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, text);
        ui.spacing_mut().slider_width = (ui.available_width() - 62.0).max(48.0);
        add(ui)
    })
    .inner
}

/// Pane title for the editor that owns note or clip shortcuts. The focused pane gets a single
/// 6 px focus dot left of its title (its workspace well also gets a focus perimeter).
pub fn editor_heading(ui: &mut Ui, text: &str, active: bool) -> Response {
    let (dot_rect, _) = ui.allocate_exact_size(vec2(6.0, 14.0), Sense::hover());
    let dot =
        ui.ctx()
            .animate_bool_with_time(ui.scope_id().with(("pane_focus_dot", text)), active, 0.12);
    if dot > 0.0 {
        ui.painter()
            .circle_filled(dot_rect.center(), 3.0, role::FOCUS.gamma_multiply(dot));
    } else {
        ui.painter()
            .circle_stroke(dot_rect.center(), 2.5, Stroke::new(1.0, palette::BORDER));
    }
    let text = heading(text).color(if active {
        palette::TEXT
    } else {
        palette::TEXT_MUTED
    });
    let response = ui
        .add(egui::Label::new(text).truncate().sense(Sense::click()))
        .on_hover_text(if active {
            "This editor has the keyboard (shortcuts apply here)"
        } else {
            "Click to send shortcuts to this editor"
        });
    if response.clicked() {
        response.surrender_focus();
    }
    response
}

/// Kept for call sites that mark their pane; the focus cue now lives on the workspace well
/// ([`workspace_well`]) and the title dot ([`editor_heading`]).
pub fn pane_focus_frame(_ui: &Ui, _top: f32, _active: bool) {}

/// Full-width ghost button with a dashed outline and a leading `+`, for "add another" slots.
pub fn dashed_button(ui: &mut Ui, text: &str) -> Response {
    let height = Size::Medium.height();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    let hovered = resp.hovered();
    let ink = if hovered {
        palette::TEXT
    } else {
        palette::TEXT_MUTED
    };
    let line = if hovered {
        palette::BORDER_STRONG
    } else {
        palette::BORDER
    };
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(radius::SM), palette::BG2);
    }
    let r = rect.shrink(0.5);
    let corners = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    for edge in corners.windows(2) {
        painter.extend(egui::Shape::dashed_line(
            &[edge[0], edge[1]],
            Stroke::new(1.0, line),
            4.0,
            3.0,
        ));
    }
    let galley = painter.layout_no_wrap(format!("+  {text}"), typography::label_regular(), ink);
    painter.galley(rect.center() - galley.size() / 2.0, galley, ink);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Rounded workspace well behind an editor pane (arrangement, editors, mixer).
pub fn workspace_well(painter: &egui::Painter, rect: Rect, fill: Color32) {
    painter.rect_filled(rect, CornerRadius::same(radius::SM), fill);
}

/// Focus perimeter drawn over a workspace well whose editor owns the keyboard.
pub fn workspace_focus(painter: &egui::Painter, rect: Rect, active: bool) {
    if active {
        painter.rect_stroke(
            rect,
            CornerRadius::same(radius::SM),
            Stroke::new(1.0, role::FOCUS.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
    }
}

/// Section heading in semibold (15 pt Title).
pub fn heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .family(semibold())
        .size(15.0)
        .color(palette::TEXT)
}

/// Small uppercase overline for card and readout sections (`SENDS`, `FILTER`, `TEMPO`).
pub fn micro_heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into().to_uppercase())
        .family(semibold())
        .size(10.5)
        .color(palette::TEXT_FAINT)
}

/// Recessed well visuals for a typed value (`DragValue`) so it reads as a readout rather
/// than a raised picker.
pub fn value_box(ui: &mut Ui, widget: impl Widget) -> Response {
    ui.scope(|ui| {
        recess_values(ui);
        ui.add(widget)
    })
    .inner
}

/// Gives every `DragValue` added to `ui` afterwards the recessed value-box look.
pub fn recess_values(ui: &mut Ui) {
    let w = &mut ui.visuals_mut().widgets;
    w.inactive.weak_bg_fill = palette::BG0;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.corner_radius = CornerRadius::same(radius::XS);
    w.hovered.weak_bg_fill = palette::BG0;
    w.hovered.bg_stroke = Stroke::new(1.0, palette::BORDER);
    w.hovered.corner_radius = CornerRadius::same(radius::XS);
    w.active.weak_bg_fill = palette::BG0;
    w.active.bg_stroke = Stroke::new(1.0, role::ACCENT);
    w.active.corner_radius = CornerRadius::same(radius::XS);
}

/// [`value_box`] at a fixed size.
pub fn value_box_sized(ui: &mut Ui, size: Vec2, widget: impl Widget) -> Response {
    ui.scope(|ui| {
        recess_values(ui);
        ui.add_sized(size, widget)
    })
    .inner
}

/// A framed read-only value (e.g. the current octave).
pub fn readout(ui: &mut Ui, text: &str, min_width: f32) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), typography::label_mono(), palette::TEXT);
    let (rect, response) = ui.allocate_exact_size(
        vec2(
            (galley.size().x + 16.0).max(min_width),
            Size::Small.height(),
        ),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::XS), palette::BG0);
    painter.galley(rect.center() - galley.size() / 2.0, galley, palette::TEXT);
    response
}

/// Themed horizontal slider: recessed 4 px rail, lit fill, `10×14` pill thumb, optional
/// unity tick, double-click reset, keyboard nudging, and automation tinting. Use
/// [`Slider::bipolar`] for center-out values such as pan.
#[must_use = "add it with `ui.add(...)`"]
pub struct Slider<'a> {
    value: &'a mut f32,
    range: std::ops::RangeInclusive<f32>,
    width: Option<f32>,
    label: String,
    reset: Option<f32>,
    tick: Option<f32>,
    tint: Option<Color32>,
    live_value: Option<f32>,
    fill: Color32,
    bipolar: bool,
    logarithmic: bool,
    height: f32,
    vertical: bool,
    step: Option<f32>,
}

impl<'a> Slider<'a> {
    pub fn new(value: &'a mut f32, range: std::ops::RangeInclusive<f32>) -> Self {
        Self {
            value,
            range,
            width: None,
            label: String::new(),
            reset: None,
            tick: None,
            tint: None,
            live_value: None,
            fill: role::ACCENT,
            bipolar: false,
            logarithmic: false,
            height: Size::Small.height(),
            vertical: false,
            step: None,
        }
    }

    /// Center-out fill with a detent notch at 0 (or the range's midpoint when 0 is outside it).
    pub fn bipolar(value: &'a mut f32, range: std::ops::RangeInclusive<f32>) -> Self {
        let mut slider = Self::new(value, range);
        slider.bipolar = true;
        slider
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Accessible name (screen readers, UI tests).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Value restored on double-click.
    pub fn reset(mut self, value: f32) -> Self {
        self.reset = Some(value);
        self
    }

    /// Small reference tick across the rail at `value` (e.g. 0 dB).
    pub fn tick(mut self, value: f32) -> Self {
        self.tick = Some(value);
        self
    }

    /// Tints the fill and thumb ring while an automation lane drives this value.
    pub fn automation(mut self, color: Option<Color32>) -> Self {
        self.tint = color;
        self
    }

    /// Shows a live audible automation marker along the rail while automated.
    pub fn live_value(mut self, value: Option<f32>) -> Self {
        self.live_value = value;
        self
    }

    pub fn fill(mut self, color: Color32) -> Self {
        self.fill = color;
        self
    }

    pub fn logarithmic(mut self, logarithmic: bool) -> Self {
        self.logarithmic = logarithmic;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// Vertical orientation (mixer faders): `width` is the throw length and
    /// `height` is the cross-axis thickness.
    pub fn vertical(mut self) -> Self {
        self.vertical = true;
        self
    }

    /// Snaps the value to multiples of `step` from the range start (stepped plug-in params).
    pub fn step_by(mut self, step: f32) -> Self {
        self.step = Some(step);
        self
    }

    fn center(&self) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        if lo < 0.0 && hi > 0.0 {
            0.0
        } else {
            (lo + hi) * 0.5
        }
    }

    fn to_norm(&self, value: f32) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        if hi <= lo {
            return 0.0;
        }
        if self.logarithmic && lo > 0.0 {
            ((value.max(lo) / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0)
        } else {
            ((value - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    }

    fn denormalize(&self, t: f32) -> f32 {
        let (lo, hi) = (*self.range.start(), *self.range.end());
        let t = t.clamp(0.0, 1.0);
        if self.logarithmic && lo > 0.0 {
            lo * (hi / lo).powf(t)
        } else {
            lo + (hi - lo) * t
        }
    }
}

impl Widget for Slider<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const THUMB: Vec2 = vec2(10.0, 14.0);
        let length = self
            .width
            .unwrap_or_else(|| ui.spacing().slider_width)
            .max(24.0);
        let alloc = if self.vertical {
            vec2(self.height, length)
        } else {
            vec2(length, self.height)
        };
        let (rect, mut response) = ui.allocate_exact_size(alloc, Sense::click_and_drag());
        let enabled = ui.is_enabled();
        let travel_x = rect.x_range().shrink(THUMB.x / 2.0);
        let travel_y = rect.y_range().shrink(THUMB.y / 2.0);
        let before = *self.value;

        if enabled {
            if response.double_clicked() {
                if let Some(reset) = self.reset {
                    *self.value = reset;
                }
            } else if (response.dragged() || response.is_pointer_button_down_on())
                && let Some(pos) = response.interact_pointer_pos()
            {
                let t = if self.vertical {
                    (travel_y.max - pos.y) / travel_y.span().max(1.0)
                } else {
                    (pos.x - travel_x.min) / travel_x.span().max(1.0)
                };
                *self.value = self.denormalize(t);
            }
            if response.has_focus() {
                // Editors drawn before this slider's panel consult
                // `slider_has_focus` so their arrow shortcuts don't steal keys.
                register_slider_focus(&response);
                let (presses, fine) = ui.input_mut(|i| {
                    let modifiers = i.modifiers;
                    if modifiers.command || modifiers.ctrl || modifiers.alt {
                        return (0, false);
                    }
                    let mut count = |key| i.count_and_consume_key(modifiers, key) as i32;
                    let presses = count(egui::Key::ArrowRight) + count(egui::Key::ArrowUp)
                        - count(egui::Key::ArrowLeft)
                        - count(egui::Key::ArrowDown);
                    (presses, modifiers.shift)
                });
                if presses != 0 {
                    if let Some(step) = self.step.filter(|s| *s > 0.0) {
                        let id = response.id.with("fine_steps");
                        let delta = ui.ctx().data_mut(|d| {
                            let carry = d.get_temp_mut_or_default::<f32>(id);
                            stepped_nudge(presses, fine, step, self.range.clone(), carry)
                        });
                        *self.value += delta;
                    } else {
                        let unit = if fine { 0.002 } else { 0.01 };
                        *self.value =
                            self.denormalize(self.to_norm(*self.value) + presses as f32 * unit);
                    }
                }
            }
            if response.lost_focus()
                || response.is_pointer_button_down_on()
                || response.double_clicked()
            {
                ui.ctx()
                    .data_mut(|d| d.remove::<f32>(response.id.with("fine_steps")));
            }
            let (lo, hi) = (*self.range.start(), *self.range.end());
            if let Some(step) = self.step.filter(|s| *s > 0.0) {
                *self.value = lo + ((*self.value - lo) / step).round() * step;
            }
            *self.value = self.value.clamp(lo.min(hi), hi.max(lo));
        }
        if *self.value != before {
            response.mark_changed();
        }
        let value = *self.value;
        let label = self.label.clone();
        response.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(value), &label));

        if ui.is_rect_visible(rect) {
            let hover = ui.ctx().animate_bool_with_time(
                response.id.with("hover"),
                enabled && (response.hovered() || response.dragged()),
                0.09,
            );
            let focus = ui.ctx().animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                0.10,
            );
            let painter = ui.painter();
            let center = rect.center();
            let thumb_size = if self.vertical {
                vec2(THUMB.y, THUMB.x)
            } else {
                THUMB
            };
            let rail = if self.vertical {
                Rect::from_x_y_ranges(
                    (center.x - 2.0)..=(center.x + 2.0),
                    rect.y_range().shrink(1.0),
                )
            } else {
                Rect::from_x_y_ranges(
                    rect.x_range().shrink(1.0),
                    (center.y - 2.0)..=(center.y + 2.0),
                )
            };
            painter.rect(
                rail,
                CornerRadius::same(2),
                palette::BG0,
                if hover > 0.0 {
                    Stroke::new(1.0, palette::BORDER.gamma_multiply(hover))
                } else {
                    Stroke::NONE
                },
                StrokeKind::Outside,
            );
            // Position along the throw (0 = min, 1 = max), then map to a point.
            let point_of = |v: f32| {
                let t = self.to_norm(v);
                if self.vertical {
                    pos2(center.x, egui::lerp(travel_y.flipped(), t))
                } else {
                    pos2(egui::lerp(travel_x, t), center.y)
                }
            };
            let thumb_pos = point_of(value);
            let fill_color = {
                let base = self.tint.unwrap_or(self.fill);
                if enabled {
                    base
                } else {
                    mix(base, palette::BG1, 0.6)
                }
            };
            let fill_rect = if self.bipolar {
                let c = point_of(self.center());
                if self.vertical {
                    Rect::from_min_max(
                        pos2(rail.left(), c.y.min(thumb_pos.y)),
                        pos2(rail.right(), c.y.max(thumb_pos.y)),
                    )
                } else {
                    Rect::from_min_max(
                        pos2(c.x.min(thumb_pos.x), rail.top()),
                        pos2(c.x.max(thumb_pos.x), rail.bottom()),
                    )
                }
            } else if self.vertical {
                Rect::from_min_max(
                    pos2(rail.left(), thumb_pos.y),
                    pos2(rail.right(), rail.bottom()),
                )
            } else {
                Rect::from_min_max(
                    pos2(rail.left(), rail.top()),
                    pos2(thumb_pos.x, rail.bottom()),
                )
            };
            if fill_rect.width() > 0.5 && fill_rect.height() > 0.5 {
                painter.rect_filled(
                    fill_rect,
                    CornerRadius::same(2),
                    fill_color.gamma_multiply(0.85),
                );
            }
            if self.bipolar {
                let c = point_of(self.center());
                if self.vertical {
                    painter.line_segment(
                        [pos2(c.x - 5.0, c.y), pos2(c.x + 5.0, c.y)],
                        Stroke::new(1.0, palette::BORDER_STRONG),
                    );
                } else {
                    painter.line_segment(
                        [pos2(c.x, center.y - 5.0), pos2(c.x, center.y + 5.0)],
                        Stroke::new(1.0, palette::BORDER_STRONG),
                    );
                }
            }
            if let Some(tick) = self.tick {
                let p = point_of(tick);
                if self.vertical {
                    for (a, b) in [
                        (rect.left() + 1.0, rail.left() - 2.0),
                        (rail.right() + 2.0, rect.right() - 1.0),
                    ] {
                        painter.line_segment(
                            [pos2(a, p.y), pos2(b, p.y)],
                            Stroke::new(1.0, palette::TEXT_FAINT),
                        );
                    }
                } else {
                    for (a, b) in [
                        (rect.top() + 1.0, rail.top() - 2.0),
                        (rail.bottom() + 2.0, rect.bottom() - 1.0),
                    ] {
                        painter.line_segment(
                            [pos2(p.x, a), pos2(p.x, b)],
                            Stroke::new(1.0, palette::TEXT_FAINT),
                        );
                    }
                }
            }
            let thumb = Rect::from_center_size(thumb_pos, thumb_size);
            let thumb_fill = if enabled {
                mix(palette::TEXT_MUTED, Color32::WHITE, hover)
            } else {
                palette::BG4
            };
            painter.rect(
                thumb,
                CornerRadius::same(5),
                thumb_fill,
                Stroke::new(
                    if self.tint.is_some() { 1.5 } else { 1.0 },
                    self.tint.unwrap_or(palette::BG0),
                ),
                StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(thumb.left() + 2.5, thumb_pos.y),
                    pos2(thumb.right() - 2.5, thumb_pos.y),
                ],
                Stroke::new(1.0, palette::BG0.gamma_multiply(0.6)),
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    thumb.expand(2.0),
                    CornerRadius::same(7),
                    Stroke::new(2.0, role::FOCUS.gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            if let Some(live) = self.live_value {
                let color = self.tint.unwrap_or(self.fill);
                let live_pos = point_of(live);
                painter.line_segment(
                    [
                        pos2(live_pos.x, rect.top() + 1.0),
                        pos2(live_pos.x, rect.bottom() - 1.0),
                    ],
                    Stroke::new(2.0, color),
                );
                painter.circle_filled(live_pos, 4.5, color.gamma_multiply(0.32));
                painter.circle_filled(live_pos, 2.8, Color32::WHITE);
            }
        }
        if enabled && (response.hovered() || response.dragged()) {
            ui.ctx().set_cursor_icon(if self.vertical {
                egui::CursorIcon::ResizeVertical
            } else {
                egui::CursorIcon::ResizeHorizontal
            });
        }
        response
    }
}

/// Keep the native widget, including its numeric editor and step size,
/// while reserving arrows in editors that run earlier in the frame.
pub fn native_slider(ui: &mut Ui, slider: egui::Slider<'_>) -> Response {
    let response = ui.add(slider);
    if response.has_focus() {
        register_slider_focus(&response);
    }
    response
}

fn register_slider_focus(response: &Response) {
    response.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::NULL.with("slider_focus"), response.id);
    });
}

/// Whether a slider currently owns keyboard focus. Editors drawn
/// before the panel containing the focused slider (the audio-clip panel and
/// floating plug-in windows paint after the editors) consult this so their
/// arrow-key shortcuts do not steal keys from the slider. The focused
/// widget's id is compared live, so a stale registration can never match a
/// widget that does not currently hold focus.
pub fn slider_has_focus(ctx: &egui::Context) -> bool {
    let Some(focused) = ctx.memory(|memory| memory.focused()) else {
        return false;
    };
    ctx.data(|data| data.get_temp::<egui::Id>(egui::Id::NULL.with("slider_focus"))) == Some(focused)
}

/// Paints the play triangle morphing into pause bars (`t` 0 → 1).
pub fn paint_play_pause(painter: &egui::Painter, center: Pos2, size: f32, color: Color32, t: f32) {
    let p = |x: f32, y: f32| center + vec2(x, y) * size;
    let lerp = |a: (f32, f32), b: (f32, f32)| p(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let left = vec![
        lerp((-0.4, -0.5), (-0.42, -0.5)),
        lerp((0.06, -0.24), (-0.1, -0.5)),
        lerp((0.06, 0.24), (-0.1, 0.5)),
        lerp((-0.4, 0.5), (-0.42, 0.5)),
    ];
    let right = vec![
        lerp((0.06, -0.24), (0.1, -0.5)),
        lerp((0.5, 0.0), (0.42, -0.5)),
        lerp((0.5, 0.0), (0.42, 0.5)),
        lerp((0.06, 0.24), (0.1, 0.5)),
    ];
    painter.add(egui::Shape::convex_polygon(left, color, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(right, color, Stroke::NONE));
}

/// Paints `icon` centered on `center`, `size` points across.
pub fn paint_icon(painter: &egui::Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let p = |x: f32, y: f32| center + vec2(x, y) * size;
    let thin = Stroke::new((size / 8.0).max(1.3), color);
    match icon {
        Icon::Play => paint_play_pause(painter, center, size, color, 0.0),
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(center, Vec2::splat(size * 0.80)),
                2.0,
                color,
            );
        }
        Icon::Record => {
            painter.circle_filled(center, size * 0.42, color);
        }
        Icon::Loop => {
            let r = 0.16;
            let arc = |cx: f32, cy: f32, from: f32, to: f32| -> Vec<Pos2> {
                (0..=6)
                    .map(|i| {
                        let a = from + (to - from) * i as f32 / 6.0;
                        p(cx + r * a.cos(), cy + r * a.sin())
                    })
                    .collect()
            };
            use std::f32::consts::{FRAC_PI_2, PI};
            let mut top = vec![p(-0.46, 0.06)];
            top.extend(arc(-0.30, -0.12, PI, PI + FRAC_PI_2));
            top.push(p(0.22, -0.28));
            let mut bottom = vec![p(0.46, -0.06)];
            bottom.extend(arc(0.30, 0.12, 0.0, FRAC_PI_2));
            bottom.push(p(-0.22, 0.28));
            painter.add(egui::Shape::line(top, thin));
            painter.add(egui::Shape::line(bottom, thin));
            let head = 0.14;
            painter.add(egui::Shape::convex_polygon(
                vec![p(0.44, -0.28), p(0.22, -0.28 - head), p(0.22, -0.28 + head)],
                color,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![p(-0.44, 0.28), p(-0.22, 0.28 + head), p(-0.22, 0.28 - head)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Metronome => {
            let body = [
                p(-0.36, 0.5),
                p(0.36, 0.5),
                p(0.14, -0.5),
                p(-0.14, -0.5),
                p(-0.36, 0.5),
            ];
            painter.add(egui::Shape::line(body.to_vec(), thin));
            painter.line_segment([p(0.0, 0.3), p(0.32, -0.42)], thin);
        }
        Icon::Plus => {
            painter.line_segment([p(-0.42, 0.0), p(0.42, 0.0)], thin);
            painter.line_segment([p(0.0, -0.42), p(0.0, 0.42)], thin);
        }
        Icon::Minus => {
            painter.line_segment([p(-0.42, 0.0), p(0.42, 0.0)], thin);
        }
        Icon::ChevronUp => {
            painter.add(egui::Shape::line(
                vec![p(-0.42, 0.2), p(0.0, -0.22), p(0.42, 0.2)],
                thin,
            ));
        }
        Icon::ChevronDown => {
            painter.add(egui::Shape::line(
                vec![p(-0.42, -0.2), p(0.0, 0.22), p(0.42, -0.2)],
                thin,
            ));
        }
        Icon::Close => {
            painter.line_segment([p(-0.36, -0.36), p(0.36, 0.36)], thin);
            painter.line_segment([p(-0.36, 0.36), p(0.36, -0.36)], thin);
        }
        Icon::Fit => {
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = p(0.45 * sx, 0.45 * sy);
                painter.line_segment([corner, corner - vec2(0.3 * sx, 0.0) * size], thin);
                painter.line_segment([corner, corner - vec2(0.0, 0.3 * sy) * size], thin);
            }
        }
        Icon::Help => {
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "?",
                FontId::new(size * 1.15, semibold()),
                color,
            );
        }
        Icon::Window => {
            let r = Rect::from_center_size(center, vec2(size * 0.95, size * 0.8));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            painter.line_segment(
                [
                    pos2(r.left(), r.top() + size * 0.22),
                    pos2(r.right(), r.top() + size * 0.22),
                ],
                thin,
            );
        }
        Icon::Monitor => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    p(-0.46, -0.14),
                    p(-0.24, -0.14),
                    p(0.02, -0.4),
                    p(0.02, 0.4),
                    p(-0.24, 0.14),
                    p(-0.46, 0.14),
                ],
                color,
                Stroke::NONE,
            ));
            for radius in [0.2, 0.38] {
                let points = (0..=8)
                    .map(|i| {
                        let a = -0.9 + 1.8 * i as f32 / 8.0;
                        p(0.08 + radius * a.cos(), radius * a.sin())
                    })
                    .collect();
                painter.add(egui::Shape::line(points, thin));
            }
        }
        Icon::Automation => {
            let nodes = [p(-0.46, 0.3), p(-0.12, -0.3), p(0.14, 0.1), p(0.46, -0.22)];
            painter.add(egui::Shape::line(nodes.to_vec(), thin));
            for node in nodes {
                painter.circle_filled(node, size * 0.1, color);
            }
        }
        Icon::Alert => {
            painter.add(egui::Shape::convex_polygon(
                vec![p(0.0, -0.5), p(0.5, 0.42), p(-0.5, 0.42)],
                color,
                Stroke::NONE,
            ));
            let ink = palette::TEXT_ON_LIGHT;
            painter.line_segment([p(0.0, -0.18), p(0.0, 0.12)], Stroke::new(1.4, ink));
            painter.circle_filled(p(0.0, 0.27), 0.9, ink);
        }
        Icon::Search => {
            painter.circle_stroke(p(-0.10, -0.10), size * 0.30, thin);
            painter.line_segment([p(0.12, 0.12), p(0.42, 0.42)], thin);
        }
        Icon::Undo | Icon::Redo => {
            // The arrowhead sits at `-0.36 * dir`, so Undo (pointing left) needs dir = +1.
            let dir = if icon == Icon::Undo { 1.0 } else { -1.0 };
            let pts = [
                p(-0.34 * dir, 0.32),
                p(0.12 * dir, 0.32),
                p(0.34 * dir, 0.18),
                p(0.34 * dir, -0.04),
                p(0.12 * dir, -0.18),
                p(-0.34 * dir, -0.18),
            ];
            painter.add(egui::Shape::line(pts.to_vec(), thin));
            painter.add(egui::Shape::line(
                vec![
                    p(-0.12 * dir, -0.38),
                    p(-0.36 * dir, -0.18),
                    p(-0.12 * dir, 0.02),
                ],
                thin,
            ));
        }
        Icon::Check => {
            painter.add(egui::Shape::line(
                vec![p(-0.38, 0.02), p(-0.10, 0.30), p(0.42, -0.28)],
                thin,
            ));
        }
        Icon::Music => {
            painter.circle_filled(p(-0.26, 0.30), size * 0.15, color);
            painter.circle_filled(p(0.26, 0.20), size * 0.15, color);
            painter.line_segment([p(-0.13, 0.28), p(-0.13, -0.34)], thin);
            painter.line_segment([p(0.39, 0.18), p(0.39, -0.42)], thin);
            painter.line_segment(
                [p(-0.13, -0.34), p(0.39, -0.42)],
                Stroke::new((size / 5.5).max(1.8), color),
            );
        }
        Icon::Mic => {
            let body = Rect::from_center_size(p(0.0, -0.14), vec2(size * 0.34, size * 0.50));
            painter.rect_stroke(body, size * 0.17, thin, StrokeKind::Inside);
            let cradle: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI * i as f32 / 8.0;
                    p(0.32 * a.cos(), -0.06 + 0.32 * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(cradle, thin));
            painter.line_segment([p(0.0, 0.26), p(0.0, 0.44)], thin);
            painter.line_segment([p(-0.20, 0.44), p(0.20, 0.44)], thin);
        }
        Icon::MoreVert => {
            let r = (size * 0.095).max(1.2);
            for y in [-0.32, 0.0, 0.32] {
                painter.circle_filled(p(0.0, y), r, color);
            }
        }
        Icon::Sliders => {
            // Left-sidebar panel: a filled sidebar strip, a divider, and control rows
            // in the remaining area.
            let r = Rect::from_center_size(center, vec2(size * 0.92, size * 0.76));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            let split_x = r.left() + size * 0.28;
            let sidebar = Rect::from_min_max(
                pos2(r.left() + 1.0, r.top() + 1.0),
                pos2(split_x, r.bottom() - 1.0),
            );
            painter.rect_filled(sidebar, 1.0, color.gamma_multiply(0.85));
            painter.line_segment([pos2(split_x, r.top()), pos2(split_x, r.bottom())], thin);
            for (y, x) in [(-0.19, 0.20), (0.0, 0.06), (0.19, 0.14)] {
                painter.line_segment([p(-0.08, y), p(0.38, y)], thin);
                painter.circle_filled(p(x, y), (size * 0.09).max(1.2), color);
            }
        }
        Icon::Piano => {
            // Mini piano: white-key divisions full height, two black keys hanging
            // from the top edge between the white keys.
            let r = Rect::from_center_size(center, vec2(size * 0.92, size * 0.72));
            painter.rect_stroke(r, 1.5, thin, StrokeKind::Inside);
            for dx in [-0.23, 0.0, 0.23] {
                painter.line_segment([p(dx, -0.36), p(dx, 0.36)], thin);
            }
            for dx in [-0.115, 0.115] {
                let bk = Rect::from_min_max(p(dx - 0.07, -0.34), p(dx + 0.07, 0.02));
                painter.rect_filled(bk, 0.5, color);
            }
        }
    }
}

/// 0..=1 brightness of a once-per-second pulse (for "recording").
/// Holds steady at full brightness when motion is reduced.
pub fn pulse(ctx: &egui::Context, hz: f64) -> f32 {
    if reduced_motion(ctx) {
        return 1.0;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    let t = ctx.input(|i| i.time) * hz;
    (0.5 + 0.5 * (t * std::f64::consts::TAU).cos()) as f32
}

/// Shift moves at one fifth speed. Keep fractions on this focused
/// slider until they make a legal whole step for the plug-in.
fn stepped_nudge(
    presses: i32,
    fine: bool,
    step: f32,
    range: std::ops::RangeInclusive<f32>,
    carry: &mut f32,
) -> f32 {
    let normal = ((range.end() - range.start()).abs() * 0.01 / step)
        .round()
        .max(1.0);
    let units = normal * presses as f32;
    if !fine {
        *carry = 0.;
        return units * step;
    }
    // Work in fifths, so five taps always give exactly one normal tap.
    let fifths = *carry + units;
    *carry = fifths % 5.;
    (fifths / 5.).trunc() * step
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Colors live in this file only: every other module names a token, so a
    /// palette change is one edit here.
    #[test]
    fn colors_are_only_defined_in_the_theme() {
        fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, found);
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
                                !pat.ends_with('(')
                                    || rest.starts_with(|c: char| c.is_ascii_digit())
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
                        let shown = Rect::from_min_size(t.pos, t.galley.size())
                            .intersect(clipped.clip_rect);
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
}
