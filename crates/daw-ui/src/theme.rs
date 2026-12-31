//! OverDAW design system: Material 3–inspired dark tonal surfaces, semantic role colors,
//! typography, vector icons, and reusable workstation widgets.
//!
//! Rules of thumb:
//! - Prefer tonal surface stepping (`BG0` -> `BG1` -> `CARD` -> `BG3`) over heavy borders.
//! - One **Primary** button per view (the action the view exists for).
//! - What a control does shows in its shape at rest. A **filled** button acts or opens a
//!   menu (**Secondary**, or **Ghost** inside toolbars). A **well** ([`Kind::Field`],
//!   [`Dropdown`], value boxes) holds a value to change. An **outline** is a switch that is
//!   off, and **color** means it is on.
//! - **Danger** for destructive actions (red appears on hover / focus, not at rest).
//! - Each on-state color has exactly one meaning (see [`role`]). Solid fills are for play,
//!   record, mute and solo; every other switch lights up as a tint.
//! - Heights come from [`Size`] (20 / 24 / 32 pt); radii from [`radius`] (4 / 5 / 9 / 12 pt).
//! - Colors come from the theme the user picked (see [`themes`]), so read them while
//!   drawing and never keep one across frames.

pub(crate) mod themes;

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, FontId, Margin, Pos2, Rect, Response, Sense,
    Shadow, Stroke, StrokeKind, Ui, Vec2, Widget, pos2, vec2,
};

/// The 4-step corner radius ramp.
pub mod radius {
    /// Notes, value boxes, keycaps, meter wells, progress tracks.
    pub const XS: u8 = 4;
    /// Buttons, track cards, clip cards, workspace wells, segmented tracks.
    pub const SM: u8 = 5;
    /// Inspector cards, transport capsules, popovers, snackbars, menus.
    pub const MD: u8 = 9;
    /// Dialogs and command palette.
    pub const LG: u8 = 12;
}

/// The opt-in Pattern Desk's names for the shared surfaces and roles.
pub mod pattern_desk {
    use super::{palette, role};
    use eframe::egui::Color32;
    pub fn ink() -> Color32 {
        palette::bg1()
    }
    pub fn slate() -> Color32 {
        palette::bg3()
    }
    pub fn edge() -> Color32 {
        palette::line_soft()
    }
    pub fn paper() -> Color32 {
        palette::text()
    }
    pub fn soft() -> Color32 {
        palette::text_muted()
    }
    pub fn mint() -> Color32 {
        role::accent()
    }
    pub const BRASS: Color32 = role::LOOP;
    pub const CORAL: Color32 = role::DANGER;
}

/// Surface and text colors (Material 3 Dark cool slate-navy tonal ramp).
pub mod palette {
    use eframe::egui::Color32;

    /// Deepest window/recessed background behind panels and readouts (`surface_dim`).
    pub fn bg0() -> Color32 {
        super::themes::colors().surfaces.bg0
    }
    /// Recessed workspace canvas (timeline lanes, piano grid).
    pub fn canvas() -> Color32 {
        super::themes::colors().surfaces.canvas
    }
    /// Alternate bar shading on the canvas (zebra bars).
    pub fn canvas_alt() -> Color32 {
        super::themes::colors().surfaces.canvas_alt
    }
    /// Primary panels (`surface`).
    pub fn bg1() -> Color32 {
        super::themes::colors().surfaces.bg1
    }
    /// Tonal cards sitting on `BG1` (`surface_container`).
    pub fn card() -> Color32 {
        super::themes::colors().surfaces.card
    }
    /// Raised surfaces: dialogs, menus, popovers, snackbars (`surface_container_high`).
    pub fn bg2() -> Color32 {
        super::themes::colors().surfaces.bg2
    }
    /// Controls at rest (`surface_container_highest`).
    pub fn bg3() -> Color32 {
        super::themes::colors().surfaces.bg3
    }
    /// Controls on hover.
    pub fn bg4() -> Color32 {
        super::themes::colors().surfaces.bg4
    }
    /// Subtle structural hairline between sections (`outline_variant`, ~7% white).
    pub const DIVIDER: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
    /// Edge of a filled button, which its fill already sets apart (~10% white).
    pub const BORDER_SOFT: Color32 = Color32::from_rgba_premultiplied(26, 26, 26, 26);
    /// Control borders and text inputs (`outline`, ~16% white).
    pub const BORDER: Color32 = Color32::from_rgba_premultiplied(41, 41, 41, 41);
    /// Borders on hover / emphasis (~28% white).
    pub const BORDER_STRONG: Color32 = Color32::from_rgba_premultiplied(72, 72, 72, 72);
    /// Primary text.
    pub fn text() -> Color32 {
        super::themes::colors().surfaces.text
    }
    /// Secondary text and labels (≥ 7:1 on BG1).
    pub fn text_muted() -> Color32 {
        super::themes::colors().surfaces.text_muted
    }
    /// Recessed display wells: device graphs, meter bodies, velocity lanes.
    pub fn well() -> Color32 {
        super::themes::colors().surfaces.well
    }
    /// Unlit meter columns and lane headers, one step above a well.
    pub fn well_raised() -> Color32 {
        super::themes::colors().surfaces.well_raised
    }
    /// Hairline around mixer strips and track headers when not selected.
    pub fn strip_border() -> Color32 {
        super::themes::colors().surfaces.strip_border
    }
    /// Hints and disabled text (≥ 4.5:1 on BG0 through BG3).
    pub fn text_faint() -> Color32 {
        super::themes::colors().surfaces.text_faint
    }
    /// Text on light fills (amber, gold, teal).
    pub const TEXT_ON_LIGHT: Color32 = Color32::from_rgb(16, 19, 25);
    /// Brightest text: track names and active key labels.
    pub fn text_bright() -> Color32 {
        super::themes::colors().surfaces.text_bright
    }
    /// Placeholder text inside editors ("Audio unavailable").
    pub fn text_dim() -> Color32 {
        super::themes::colors().surfaces.text_dim
    }
    /// Pure white for selected handles, text on colored clips and light tints.
    /// Use [`super::alpha`] for the translucent hairlines and glints.
    pub const HIGHLIGHT: Color32 = Color32::WHITE;
    /// Pure black for handle outlines and shading, usually through [`super::alpha`].
    pub const SHADOW: Color32 = Color32::BLACK;
    /// Near-black wash for out-of-range areas, fade masks and tick shadows.
    pub const SCRIM: Color32 = Color32::from_rgb(8, 10, 14);
    /// Outline of editor wells, velocity lanes and device meters.
    pub fn line() -> Color32 {
        super::themes::colors().surfaces.line
    }
    /// Center and guide lines inside device displays and lanes.
    pub fn line_soft() -> Color32 {
        super::themes::colors().surfaces.line_soft
    }
    /// Line between arrangement lanes, and idle grips.
    pub fn lane_divider() -> Color32 {
        super::themes::colors().surfaces.lane_divider
    }
    /// Sunken strips: rulers, the piano-roll key gutter, lane labels.
    pub fn sunken() -> Color32 {
        super::themes::colors().surfaces.sunken
    }
    /// Section headers in the track list, and idle drum pads.
    pub fn header() -> Color32 {
        super::themes::colors().surfaces.header
    }
    /// Automation lane headers in the track list.
    pub fn lane_header() -> Color32 {
        super::themes::colors().surfaces.lane_header
    }
    /// The master bus's automation lane headers.
    pub fn master_lane_header() -> Color32 {
        super::themes::colors().surfaces.master_lane_header
    }
    /// Selected row in the track list.
    pub fn selected_row() -> Color32 {
        super::themes::colors().surfaces.selected_row
    }
    /// Filler below the last track.
    pub fn spacer() -> Color32 {
        super::themes::colors().surfaces.spacer
    }
    /// Outline of the pinned master strip.
    pub fn master_edge() -> Color32 {
        super::themes::colors().surfaces.master_edge
    }
    /// Muted clips.
    pub fn muted_fill() -> Color32 {
        super::themes::colors().surfaces.muted_fill
    }
    /// Notes and velocity bars past the clip's end.
    pub fn disabled() -> Color32 {
        super::themes::colors().surfaces.disabled
    }
}

/// Editor grids: piano-roll rows, arrangement lanes and rulers.
pub mod grid {
    use eframe::egui::Color32;

    /// Piano-roll row (white key).
    pub fn row() -> Color32 {
        super::themes::colors().grid.row
    }
    /// Piano-roll row for each C.
    pub fn row_c() -> Color32 {
        super::themes::colors().grid.row_c
    }
    /// Piano-roll row (black key).
    pub fn row_black() -> Color32 {
        super::themes::colors().grid.row_black
    }
    /// Rows in the chosen scale, the root and the rest.
    pub fn row_root() -> Color32 {
        super::themes::colors().grid.row_root
    }
    pub fn row_in_scale() -> Color32 {
        super::themes::colors().grid.row_in_scale
    }
    /// Rows outside the chosen scale.
    pub fn row_off_scale() -> Color32 {
        super::themes::colors().grid.row_off_scale
    }
    /// Octave lines in the piano roll, bar lines in the arrangement.
    pub fn major_line() -> Color32 {
        super::themes::colors().grid.major_line
    }
    /// Row lines in the piano roll, beat lines in the arrangement.
    pub fn minor_line() -> Color32 {
        super::themes::colors().grid.minor_line
    }
    /// Piano-roll vertical lines: bar, beat and subdivision.
    pub fn bar_line() -> Color32 {
        super::themes::colors().grid.bar_line
    }
    pub fn beat_line() -> Color32 {
        super::themes::colors().grid.beat_line
    }
    pub fn sub_line() -> Color32 {
        super::themes::colors().grid.sub_line
    }
    /// Arrangement lane background.
    pub fn lane() -> Color32 {
        super::themes::colors().grid.lane
    }
    /// Lane of the selected track.
    pub fn lane_selected() -> Color32 {
        super::themes::colors().grid.lane_selected
    }
    /// Odd lanes (zebra striping).
    pub fn lane_alt() -> Color32 {
        super::themes::colors().grid.lane_alt
    }
    /// Odd take lanes.
    pub fn take_alt() -> Color32 {
        super::themes::colors().grid.take_alt
    }
    /// The piano roll's ruler strip.
    pub fn ruler() -> Color32 {
        super::themes::colors().grid.ruler
    }
    /// Bar numbers on the rulers.
    pub fn ruler_text() -> Color32 {
        super::themes::colors().grid.ruler_text
    }
    /// Ruler ticks for bars and beats.
    pub fn ruler_bar() -> Color32 {
        super::themes::colors().grid.ruler_bar
    }
    pub fn ruler_beat() -> Color32 {
        super::themes::colors().grid.ruler_beat
    }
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

    /// Low to high frequencies. No red: that marks a problem.
    pub const FREQUENCY_BANDS: [Color32; 5] = [
        Color32::from_rgb(166, 138, 244),
        Color32::from_rgb(112, 168, 250),
        Color32::from_rgb(106, 206, 190),
        Color32::from_rgb(186, 214, 120),
        Color32::from_rgb(236, 200, 108),
    ];
    /// Primary M3 Dark accent (`#8AB4F8` Google Dark Blue).
    pub fn accent() -> Color32 {
        super::themes::accent_colors().accent
    }
    /// Ink on filled Primary buttons (`#062E6F`, WCAG AA/AAA on `ACCENT`).
    pub fn on_primary() -> Color32 {
        super::themes::accent_colors().on_primary
    }
    /// Tonal container for selected segments & active tonal chips (`#345282`),
    /// clearly brighter than a control at rest.
    pub fn primary_container() -> Color32 {
        super::themes::accent_colors().primary_container
    }
    /// Text/icon inside `PRIMARY_CONTAINER` (`#EEF4FF`).
    pub fn on_primary_container() -> Color32 {
        super::themes::accent_colors().on_primary_container
    }
    /// Hover accent (`#A8C7FA`).
    pub fn accent_hover() -> Color32 {
        super::themes::accent_colors().accent_hover
    }
    /// Unified keyboard focus ring across all editors.
    pub fn focus() -> Color32 {
        accent()
    }
    /// Playhead needle and scrubber handle.
    pub const PLAYHEAD: Color32 = Color32::from_rgb(110, 214, 255);
    /// Studio transport / dBFS numeric readout ink (`#E4E9F1`).
    pub fn readout() -> Color32 {
        super::palette::text()
    }
    /// Record arm and recording.
    pub const RECORD: Color32 = Color32::from_rgb(198, 60, 68);
    /// The record dot on a dark control: `RECORD` itself is a fill for white
    /// text and too dark to stand out as a glyph.
    pub const RECORD_ICON: Color32 = Color32::from_rgb(242, 98, 104);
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
    pub const DANGER: Color32 = Color32::from_rgb(234, 108, 104);
    /// M3 Dark error container (`#3B1E24`) for error snackbars and alerts.
    pub const DANGER_CONTAINER: Color32 = Color32::from_rgb(59, 30, 36);
    /// Text/icon on `DANGER_CONTAINER` (`#FFB4AB`).
    pub const ON_DANGER_CONTAINER: Color32 = Color32::from_rgb(255, 180, 171);
    /// Audio online indicator.
    pub const ONLINE: Color32 = Color32::from_rgb(76, 188, 120);
    /// Live numeric displays: playhead, timecode, master level.
    pub fn display() -> Color32 {
        readout()
    }
    /// Where a dragged file or clip will land.
    pub const DROP_TARGET: Color32 = PLAY;
    /// First of the section colors.
    pub const SECTION: Color32 = Color32::from_rgb(138, 180, 248);
    /// Timeline markers.
    pub const MARKER: Color32 = Color32::from_rgb(242, 154, 118);
    /// Automation lanes.
    pub const AUTO_VOLUME: Color32 = Color32::from_rgb(242, 192, 104);
    pub const AUTO_PAN: Color32 = Color32::from_rgb(128, 206, 246);
    pub const AUTO_PARAM: Color32 = Color32::from_rgb(192, 152, 246);
    /// The playhead line across the editors and the overview needle.
    pub const PLAYHEAD_LINE: Color32 = Color32::from_rgb(110, 232, 255);
    /// A take being recorded: fill, outline and live waveform.
    pub const REC_FILL: Color32 = Color32::from_rgb(96, 30, 38);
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
    /// The well behind the audio clip editor's waveform.
    pub fn wave_well() -> Color32 {
        super::themes::colors().wave_well
    }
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

    /// 16 pt Inter SemiBold (Window titles, empty-state heading, Inspector track title).
    pub fn title() -> FontId {
        FontId::new(16.0, semibold())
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

    /// 11 pt Inter SemiBold (badges). Overlines are [`super::micro_heading`].
    pub fn micro() -> FontId {
        FontId::new(11.0, semibold())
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

/// Switches every color to `appearance`, from the next thing drawn.
pub(crate) fn set_appearance(ctx: &egui::Context, appearance: themes::Appearance) {
    themes::activate(appearance);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        // Reduce Motion lives in the same style and is not ours to change.
        let animation_time = style.animation_time;
        apply_style(style);
        style.animation_time = animation_time;
    });
    ctx.request_repaint();
}

/// A bundled face, drawn as it was designed. Hinting at the usual 13 pt stretches the
/// letters to whole pixels in height but not in width, so they look tall and squeezed.
fn face(bytes: &'static [u8]) -> Arc<FontData> {
    Arc::new(FontData::from_static(bytes).tweak(egui::FontTweak {
        hinting: Some(false),
        ..Default::default()
    }))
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
        fonts.font_data.insert(name.into(), face(bytes));
        let mut faces = fallback.clone();
        faces.insert(0, name.into());
        fonts.families.insert(family, faces);
    }
    fonts.font_data.insert(
        "JetBrains Mono NL".into(),
        face(include_bytes!(
            "../assets/jetbrains-mono/JetBrainsMonoNL-Regular.ttf"
        )),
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
            FontId::new(11.5, FontFamily::Proportional),
        ),
        (TextStyle::Body, typography::body()),
        (TextStyle::Button, typography::body_medium()),
        (TextStyle::Heading, typography::title()),
        (TextStyle::Monospace, typography::label_mono()),
    ]
    .into();

    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = bg1();
    v.window_fill = bg2();
    v.faint_bg_color = card();
    v.extreme_bg_color = bg0();
    v.text_edit_bg_color = Some(bg0());
    v.window_stroke = Stroke::new(1.0, DIVIDER);
    v.window_corner_radius = CornerRadius::same(radius::LG);
    v.window_shadow = SHADOW_ELEVATED;
    v.menu_corner_radius = CornerRadius::same(radius::MD);
    v.popup_shadow = SHADOW_POPUP;
    v.weak_text_color = Some(text_faint());
    v.hyperlink_color = role::accent();
    v.error_fg_color = role::ON_DANGER_CONTAINER;
    v.warn_fg_color = role::SOLO;
    v.selection.bg_fill = role::primary_container();
    v.selection.stroke = Stroke::new(1.0, role::on_primary_container());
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
    v.widgets.noninteractive = widget(card(), bg1(), DIVIDER, text_muted(), 0.0);
    v.widgets.inactive = widget(bg3(), bg0(), BORDER_SOFT, text(), 0.0);
    v.widgets.hovered = widget(bg4(), bg0(), BORDER_STRONG, Color32::WHITE, 0.0);
    v.widgets.active = widget(bg4(), bg2(), role::accent(), Color32::WHITE, 0.0);
    v.widgets.open = widget(bg4(), bg3(), role::accent(), Color32::WHITE, 0.0);
    // Plain egui widgets (menu rows, labels, checkboxes) have no disabled colors
    // of their own, so fade them. Themed widgets carry their own quiet disabled
    // tokens and undo the fade with `own_painter`.
    v.disabled_alpha = DISABLED_ALPHA;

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

/// Opacity of disabled plain egui widgets.
const DISABLED_ALPHA: f32 = 0.5;

/// The painter for a widget that draws its own disabled look, without egui's
/// blanket fade on top of it.
fn own_painter(ui: &Ui) -> egui::Painter {
    let mut painter = ui.painter().clone();
    if !ui.is_enabled() {
        painter.set_opacity(painter.opacity() / DISABLED_ALPHA);
    }
    painter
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
    /// A well that shows the current value and opens a picker.
    Field,
}

/// How a toggle shows its on state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStyle {
    /// Solid role-colored fill (record armed, mute, solo, loop).
    Solid,
    /// Tinted fill with role-colored text, for "normal" on states such as input
    /// monitoring, so a column of them doesn't shout.
    Tint,
    /// On, but only waiting: a colored mark with no fill, for a state nearly
    /// every row shares.
    Quiet,
}

/// How a track's Monitor switch looks. It is on for nearly every track and does
/// nothing until the track is armed, so it lights only then; a track whose
/// monitoring is off is the one that stands out, with a struck-through icon.
pub fn monitor_look(on: bool, armed: bool) -> (Icon, OnStyle) {
    (
        if on { Icon::Monitor } else { Icon::MonitorOff },
        if armed { OnStyle::Tint } else { OnStyle::Quiet },
    )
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
    ChevronLeft,
    ChevronRight,
    Close,
    Fit,
    Window,
    Alert,
    /// Speaker: input monitoring.
    Monitor,
    MonitorOff,
    /// Breakpoint curve: automation lanes.
    Automation,
    /// Magnifying glass: command palette and parameter filters.
    Search,
    Undo,
    Redo,
    Music,
    Mic,
    /// Vertical 3-dot overflow menu (`⋮`).
    MoreVert,
    /// Left-sidebar panel: Track Inspector toggle.
    Sliders,
    /// Mini piano keys: Keyboard panel toggle.
    Piano,
    /// Two chain links: clips that share a phrase.
    Link,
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
    acts: bool,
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
            acts: false,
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

    /// A [`toggled`](Self::toggled) button that does something now rather than
    /// setting a mode, such as Play. It stays filled while off.
    pub fn acts(mut self) -> Self {
        self.acts = true;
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

    /// Rounds only some corners, for the two halves of a split button. A half that
    /// is square on the left draws over its neighbor's edge, so they share one line.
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

/// `color` moved `t` of the way toward white (highlights, flashes, glints).
pub fn lighten(color: Color32, t: f32) -> Color32 {
    mix(color, Color32::WHITE, t)
}

/// Mixes two colors in gamma space (`t = 0` → `a`).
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
        let clear = Color32::TRANSPARENT;
        let rest = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: color,
                border: color,
                text: text_on(color),
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                // Panel toggles use the accent. There can be many on at once, so
                // they are tinted lighter than a status such as input monitoring.
                fill: mix(
                    bg2(),
                    color,
                    if color == role::accent() { 0.16 } else { 0.34 },
                ),
                border: color.gamma_multiply(0.7),
                text: mix(text(), color, 0.45),
            },
            (Some((true, color, OnStyle::Quiet)), _) => Look {
                fill: clear,
                border: BORDER,
                text: mix(text_muted(), color, 0.5),
            },
            (Some((false, ..)) | None, Kind::Ghost) => Look {
                fill: clear,
                border: clear,
                text: text_muted(),
            },
            // A switch that is off is an outline. It fills only when it is on.
            (Some((false, ..)), _) if !self.acts => Look {
                fill: clear,
                border: BORDER,
                text: text_muted(),
            },
            (_, Kind::Secondary) => Look {
                fill: bg3(),
                // Without an edge the button disappears on a selected row or
                // strip, whose fill is nearly the same.
                border: BORDER_SOFT,
                text: text(),
            },
            (_, Kind::Field) => Look {
                fill: bg0(),
                border: BORDER,
                text: text(),
            },
            (_, Kind::Primary) => Look {
                fill: role::accent(),
                border: role::accent(),
                text: role::on_primary(),
            },
            (_, Kind::Danger) => Look {
                fill: bg3(),
                border: BORDER_SOFT,
                text: role::ON_DANGER_CONTAINER,
            },
        };
        if !enabled {
            return match (self.toggle, self.kind) {
                // A switch that is on stays recognizable while it can't be pressed.
                (Some((true, color, OnStyle::Solid)), _) => {
                    let fill = mix(color, bg1(), 0.5);
                    Look {
                        fill,
                        border: fill,
                        text: text_on(fill),
                    }
                }
                (Some((true, _, OnStyle::Tint)), _) => Look {
                    fill: mix(rest.fill, bg1(), 0.55),
                    border: clear,
                    text: text_muted(),
                },
                (Some((true, _, OnStyle::Quiet)), _) | (_, Kind::Ghost) => Look {
                    fill: clear,
                    border: clear,
                    text: text_faint(),
                },
                (Some(_), _) if !self.acts => Look {
                    fill: clear,
                    border: DIVIDER,
                    text: text_faint(),
                },
                (_, Kind::Field) => Look {
                    fill: rest.fill,
                    border: DIVIDER,
                    text: text_faint(),
                },
                // Everything else sinks toward the panel, readable but plainly
                // not a button that is waiting to be pressed.
                _ => Look {
                    fill: disabled_fill(),
                    border: clear,
                    text: text_faint(),
                },
            };
        }
        let hovered = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: mix(
                    color,
                    if rest.text == Color32::WHITE {
                        bg1()
                    } else {
                        Color32::WHITE
                    },
                    0.12,
                ),
                border: mix(color, Color32::WHITE, 0.28),
                text: rest.text,
            },
            // Brighter in its own color, so it never fades toward "off".
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: mix(rest.fill, color, 0.12),
                border: color,
                text: Color32::WHITE,
            },
            (Some((true, color, OnStyle::Quiet)), _) => Look {
                fill: bg3(),
                border: BORDER_STRONG,
                text: mix(text(), color, 0.45),
            },
            (Some((false, ..)) | None, Kind::Ghost) => Look {
                fill: bg3(),
                border: clear,
                text: text(),
            },
            (Some((false, ..)), _) if !self.acts => Look {
                fill: bg3(),
                border: BORDER_STRONG,
                text: text(),
            },
            (_, Kind::Primary) => Look {
                fill: mix(role::accent(), Color32::WHITE, 0.14),
                border: role::accent_hover(),
                text: role::on_primary(),
            },
            (_, Kind::Danger) => Look {
                fill: mix(role::DANGER, bg1(), 0.42),
                border: role::DANGER,
                text: Color32::WHITE,
            },
            (_, Kind::Field) => Look {
                fill: mix(bg0(), bg3(), 0.35),
                border: BORDER_STRONG,
                text: Color32::WHITE,
            },
            (_, Kind::Secondary) => Look {
                fill: bg4(),
                border: BORDER_STRONG,
                text: Color32::WHITE,
            },
        };
        let mut look = Look {
            fill: mix(rest.fill, hovered.fill, hover),
            border: mix(rest.border, hovered.border, hover),
            text: mix(rest.text, hovered.text, hover),
        };
        // A held button sinks below where it rests (no geometry shrink). Dark ink
        // on a bright fill leaves little room before the label stops reading.
        let sink = if luminance(look.text) < 0.2 {
            if self.toggle.is_some() { 0.08 } else { 0.14 }
        } else if matches!(self.toggle, Some((true, ..))) || self.kind == Kind::Danger {
            0.35
        } else {
            0.45
        };
        look.fill = mix(look.fill, bg0(), sink * press);
        look
    }
}

/// Fill of a button that can't be pressed.
fn disabled_fill() -> Color32 {
    mix(palette::bg1(), palette::bg3(), 0.45)
}

/// The keyboard focus ring around `rect`, `focus` of the way in. A control filled
/// with the accent needs a `gap`, or the ring melts into it.
fn paint_focus_ring(
    painter: &egui::Painter,
    rect: Rect,
    corners: CornerRadius,
    focus: f32,
    gap: u8,
) {
    if focus <= 0.0 {
        return;
    }
    let grow = gap + 2;
    painter.rect_stroke(
        rect.expand(f32::from(grow)),
        corners + CornerRadius::same(grow),
        Stroke::new(2.0, role::focus().gamma_multiply(focus)),
        StrokeKind::Inside,
    );
}

impl Button {
    /// The width this button takes, for leaving room before drawing it.
    pub fn width(&self, ui: &Ui) -> f32 {
        self.measure(ui).width
    }

    fn measure(&self, ui: &Ui) -> ButtonMeasure {
        let size = self.size;
        let font = FontId::new(size.font(), medium());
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
        ButtonMeasure {
            galley,
            dot_w,
            icon_w,
            gap,
            content_w,
            width,
        }
    }
}

struct ButtonMeasure {
    galley: Option<std::sync::Arc<egui::Galley>>,
    dot_w: f32,
    icon_w: f32,
    /// Space between the dot, icon and text.
    gap: f32,
    content_w: f32,
    /// Content plus padding.
    width: f32,
}

impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        let size = self.size;
        let ButtonMeasure {
            galley,
            dot_w,
            icon_w,
            gap,
            content_w,
            width,
        } = self.measure(ui);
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
                crate::motion::duration(ui.ctx(), 0.09),
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                crate::motion::duration(ui.ctx(), 0.06),
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                crate::motion::duration(ui.ctx(), 0.10),
            );
            let look = self.look(enabled, hover, press);
            let joined = self.corners.is_some_and(|c| c.nw == 0 && c.sw == 0);
            let shape = Rect {
                min: rect.min - vec2(f32::from(u8::from(joined)), 0.0),
                ..rect
            };
            let radius = self.corners.unwrap_or(CornerRadius::same(if self.pill {
                (size.height() * 0.5).round() as u8
            } else {
                size.radius()
            }));
            let painter = &own_painter(ui);
            painter.rect(
                shape,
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
                let glow_color = self.toggle.map_or(role::accent(), |(_, color, _)| color);
                let glow = mix(glow_color, Color32::WHITE, 0.6).gamma_multiply(self.glow);
                painter.rect_stroke(rect, radius, Stroke::new(2.0, glow), StrokeKind::Inside);
            }
            let gap_around = if self.kind == Kind::Primary && self.toggle.is_none() {
                2
            } else {
                0
            };
            paint_focus_ring(painter, rect, radius, focus, gap_around);

            let mut x = rect.center().x - content_w / 2.0;
            let cy = rect.center().y;
            if let Some(dot) = self.leading_dot {
                let center = pos2(x + dot_w / 2.0, cy);
                let dot_color = if enabled {
                    dot
                } else {
                    mix(dot, palette::bg1(), 0.55)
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
        .fill(palette::card())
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
        .fill(palette::bg0())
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
                    palette::text_faint(),
                );
                let clear_w = if query.is_empty() { 0.0 } else { 22.0 };
                let field_w = (ui.available_width() - clear_w).max(60.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(query)
                        .id_salt(id_salt)
                        .hint_text(hint)
                        .align(egui::Align2::LEFT_CENTER)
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
            crate::motion::duration(ui.ctx(), 0.09),
            emath_ease_out,
        );
        let focus = ctx.animate_bool_with_time(
            response.id.with("focus"),
            response.has_focus(),
            crate::motion::duration(ui.ctx(), 0.10),
        );
        let fill = if compact {
            mix(Color32::TRANSPARENT, palette::bg3(), hover)
        } else {
            mix(palette::bg0(), palette::bg2(), hover)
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
                Stroke::new(2.0, role::focus().gamma_multiply(focus)),
                StrokeKind::Inside,
            );
        }
        if compact {
            paint_icon(
                painter,
                Icon::Search,
                rect.center(),
                Size::Medium.icon(),
                mix(palette::text_muted(), palette::text(), hover),
            );
        } else {
            paint_icon(
                painter,
                Icon::Search,
                pos2(rect.left() + 14.0, rect.center().y),
                12.0,
                mix(palette::text_faint(), palette::text_muted(), hover),
            );
            let show_placeholder = width >= 140.0;
            if show_placeholder {
                painter.text(
                    pos2(rect.left() + 26.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    placeholder,
                    typography::label_regular(),
                    mix(palette::text_faint(), palette::text_muted(), hover),
                );
            }
            if !shortcut.is_empty() && width >= 216.0 {
                let galley = painter.layout_no_wrap(
                    shortcut.to_owned(),
                    typography::micro_mono(),
                    palette::text_faint(),
                );
                let pill = Rect::from_min_size(
                    pos2(rect.right() - galley.size().x - 14.0, rect.center().y - 8.0),
                    vec2(galley.size().x + 8.0, 16.0),
                );
                painter.rect_filled(pill, CornerRadius::same(radius::XS), palette::bg2());
                painter.galley(
                    pill.center() - galley.size() / 2.0,
                    galley,
                    palette::text_faint(),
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
        palette::text_muted(),
    );
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 10.0, 18.0), Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(radius::XS),
        palette::bg0(),
        Stroke::new(1.0, palette::DIVIDER),
        StrokeKind::Inside,
    );
    painter.galley(
        rect.center() - galley.size() / 2.0,
        galley,
        palette::text_muted(),
    );
}

fn badge_text(ui: &Ui, text: &str) -> std::sync::Arc<egui::Galley> {
    ui.painter()
        .layout_no_wrap(text.to_owned(), typography::micro(), Color32::PLACEHOLDER)
}

/// Width [`badge`] will take for this text.
pub fn badge_width(ui: &Ui, text: &str) -> f32 {
    badge_text(ui, text).size().x + 12.0
}

/// Compact tonal status pill (`MIDI`, `MIC`, `AUTO`, `RETURN`).
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = badge_text(ui, text);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 18.0), Sense::hover());
    let fill = mix(palette::bg2(), color, 0.22);
    let ink = mix(palette::text(), color, 0.35);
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
    let font = FontId::new(size.font(), medium());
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
    let picked = (role::primary_container(), role::on_primary_container());
    segments(ui, id_salt, value, options, tips, size, picked)
}

/// [`segmented_with_tips`] for tabs that only choose which pane is showing. The
/// picked tab is raised, not colored, so the accent is left for the workspace and
/// the tool in hand: what a click will actually do.
pub fn tabs<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    tips: &[&str],
    size: Size,
) -> bool {
    let picked = (palette::bg4(), palette::text());
    segments(ui, id_salt, value, options, tips, size, picked)
}

/// `picked` is the fill and ink of the selected segment.
fn segments<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, &str)],
    tips: &[&str],
    size: Size,
    picked: (Color32, Color32),
) -> bool {
    let font = FontId::new(size.font(), medium());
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
    painter.rect(
        rect,
        radius,
        palette::bg0(),
        Stroke::new(1.0, palette::DIVIDER),
        StrokeKind::Inside,
    );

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
        painter.rect_filled(indicator, seg_radius, picked.0);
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
            crate::motion::duration(ui.ctx(), crate::motion::duration(ui.ctx(), 0.09)),
        );
        if !selected && hover > 0.0 {
            painter.rect_filled(
                *seg,
                seg_radius,
                mix(Color32::TRANSPARENT, palette::bg3(), hover),
            );
        }
        let focus = ui.ctx().animate_bool_with_time(
            response.id.with("focus"),
            response.has_focus(),
            crate::motion::duration(ui.ctx(), crate::motion::duration(ui.ctx(), 0.10)),
        );
        if focus > 0.0 {
            painter.rect_stroke(
                *seg,
                seg_radius,
                Stroke::new(2.0, role::focus().gamma_multiply(focus)),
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
        let unlit = mix(palette::text_muted(), palette::text(), hover);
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
                .galley(pos, galley, picked.1);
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
            color: role::accent(),
            tooltip: None,
            accessible_label: None,
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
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
                crate::motion::duration(ctx, crate::motion::duration(ui.ctx(), 0.12)),
                emath_ease_out,
            );
            let hover = ctx.animate_bool_with_time(
                response.id.with("hover"),
                enabled && response.hovered(),
                crate::motion::duration(ui.ctx(), 0.09),
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                crate::motion::duration(ui.ctx(), 0.10),
            );
            let track_rect =
                Rect::from_min_size(pos2(rect.left(), rect.center().y - TRACK.y * 0.5), TRACK);
            let on_track = if enabled {
                mix(self.color, Color32::WHITE, 0.08 * hover)
            } else {
                mix(self.color, palette::bg1(), 0.55)
            };
            let off_track = if enabled {
                mix(palette::bg3(), palette::bg4(), hover)
            } else {
                mix(palette::bg3(), palette::bg1(), 0.5)
            };
            let track_fill = mix(off_track, on_track, anim);
            let off_stroke = mix(palette::BORDER, palette::BORDER_STRONG, hover);
            let stroke_alpha = 1.0 - anim;
            let painter = &own_painter(ui);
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
                    Stroke::new(2.0, role::focus().gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            let thumb_x = egui::lerp((track_rect.left() + 9.0)..=(track_rect.right() - 9.0), anim);
            let thumb_r = egui::lerp(5.2..=6.5, anim) + 0.5 * hover;
            let on_thumb = if self.color == role::accent() {
                role::on_primary()
            } else {
                text_on(self.color)
            };
            let off_thumb = mix(palette::text_muted(), palette::text(), hover);
            let thumb_fill = if enabled {
                mix(off_thumb, on_thumb, anim)
            } else {
                mix(palette::text_faint(), palette::bg1(), 0.45)
            };
            painter.circle_filled(pos2(thumb_x, track_rect.center().y), thumb_r, thumb_fill);
            if let Some(galley) = galley {
                let text_color = if enabled {
                    mix(palette::text_muted(), palette::text(), 0.4 + 0.6 * anim)
                } else {
                    palette::text_faint()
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

/// A picker: a well showing the current value, and a popup menu of the others.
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

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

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
                crate::motion::duration(ui.ctx(), 0.09),
                emath_ease_out,
            );
            let press = ctx.animate_bool_with_time(
                response.id.with("press"),
                response.is_pointer_button_down_on() && enabled,
                crate::motion::duration(ui.ctx(), 0.06),
            );
            let focus = ctx.animate_bool_with_time(
                response.id.with("focus"),
                response.has_focus() && enabled,
                crate::motion::duration(ui.ctx(), 0.10),
            );
            let look = Button::new("")
                .kind(Kind::Field)
                .look(enabled, hover, press);
            let radius = CornerRadius::same(size.radius());
            let painter = &own_painter(ui);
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
            paint_focus_ring(painter, rect, radius, focus, 0);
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

/// A window title at the left edge, like every other dialog's. egui centers
/// title text and has no setting for it, so the text it lays out (which still
/// names the window for screen readers) is invisible and drawn again here.
pub fn window_title<'a>(text: impl Into<String>) -> egui::Atoms<'a> {
    let text = text.into();
    let shown = text.clone();
    egui::IntoAtoms::into_atoms((
        egui::RichText::new(text).color(Color32::TRANSPARENT),
        egui::Atom::paint(Vec2::ZERO, move |ui, args| {
            let margin = f32::from(ui.spacing().window_margin.left);
            let font = egui::TextStyle::Heading.resolve(ui.style());
            let color = ui.visuals().widgets.active.text_color();
            let area = ui.max_rect().shrink2(vec2(margin, 0.0));
            // Leave the close button clear.
            let mut job = egui::text::LayoutJob::simple_singleline(shown.clone(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width((area.width() - 28.0).max(40.0));
            let galley = ui.painter().layout_job(job);
            let at = pos2(area.left(), args.rect.center().y - galley.size().y * 0.5);
            ui.painter().galley(at, galley, color);
        }),
    ))
}

/// Clean Material 3 dialog sheet frame (`BG2`, `16 px` radius, `16 px` padding).
pub fn dialog_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(palette::bg2())
        .stroke(Stroke::new(1.0, palette::DIVIDER))
        .corner_radius(CornerRadius::same(radius::LG))
        .shadow(SHADOW_ELEVATED)
        .inner_margin(Margin::same(16))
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
        painter.rect_filled(track, CornerRadius::same(radius::XS), palette::bg0());
        let fill_w = (track.width() * animated).max(if animated > 0.0 { 4.0 } else { 0.0 });
        if fill_w > 0.0 {
            let fill = Rect::from_min_size(track.left_top(), vec2(fill_w, track.height()));
            painter.rect_filled(fill, CornerRadius::same(radius::XS), role::accent());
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
        .show(|ui| scroll_menu(ui, content))
        .map(|inner| inner.inner);
    (response, inner)
}

/// A menu long enough to run past a small window: it scrolls once it reaches the edge.
pub fn scroll_menu<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let edges = ui.spacing().menu_margin.sum().y + 24.0;
    let height = (ui.ctx().content_rect().height() - edges).max(96.0);
    // The bar shows without hovering, or nothing would say that there is more.
    let scroll = &mut ui.spacing_mut().scroll;
    scroll.dormant_handle_opacity = scroll.active_handle_opacity;
    // Its own strip, clear of the shortcuts at the right edge.
    scroll.floating_allocated_width = 10.0;
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .show(ui, content)
        .inner
}

/// Muted help text that wraps. Menus justify their rows, which would spread the
/// words of a wrapped line across the menu's full width.
pub fn help_text(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.weak(text.into())
    })
    .inner
}

/// A checkbox whose empty box is outlined clearly enough to be seen: egui draws it with
/// the hairline every button shares, which a button's fill makes up for and a box has not.
pub struct Check<'a>(egui::Checkbox<'a>);

impl<'a> Check<'a> {
    pub fn new(checked: &'a mut bool, text: impl egui::IntoAtoms<'a>) -> Self {
        Self(egui::Checkbox::new(checked, text))
    }
}

impl Widget for Check<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let shared = ui.visuals().widgets.inactive.bg_stroke;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, checkbox_outline());
        let response = ui.add(self.0);
        ui.visuals_mut().widgets.inactive.bg_stroke = shared;
        response
    }
}

/// [`Check`], for the many places that add one and read it back.
pub fn checkbox<'a>(
    ui: &mut Ui,
    checked: &'a mut bool,
    text: impl egui::IntoAtoms<'a>,
) -> Response {
    ui.add(Check::new(checked, text))
}

pub(crate) fn checkbox_outline() -> Color32 {
    palette::text_faint()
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
            .color(palette::text_muted()),
    )
}

/// Caption in a fixed-width column so a stack of rows lines up on a single 72 px rail.
pub fn caption_fixed(ui: &mut Ui, text: &str) {
    caption_in(ui, text, CAPTION_WIDTH);
}

fn caption_in(ui: &mut Ui, text: &str, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, Size::Small.height()), Sense::hover());
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(typography::label_regular(), palette::text_muted()),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(CAPTION_WIDTH - 4.0);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        palette::text_muted(),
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

/// Wraps a value box's text parser so that text still reading exactly as the
/// box showed it keeps the precise value. A `DragValue` commits its text when
/// focus leaves; without this, clicking into a box and out again would round
/// the value to the displayed precision (a phantom edit).
pub(crate) fn keep_unedited<'a>(
    original: f64,
    shown: String,
    parse: impl Fn(&str) -> Option<f64> + 'a,
) -> impl Fn(&str) -> Option<f64> + 'a {
    move |text| {
        if text.trim() == shown.trim() {
            Some(original)
        } else {
            parse(text)
        }
    }
}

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

/// A plug-in parameter's row: name, slider, and the value in the plug-in's own words.
pub fn readout_row(ui: &mut Ui, name: &str, slider: Slider<'_>, readout: &str) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, name);
        let gap = ui.spacing().item_spacing.x;
        let width = (ui.available_width() - VALUE_WIDTH - gap).max(40.0);
        let slider = ui.add(slider.width(width));
        let (rect, _) =
            ui.allocate_exact_size(vec2(VALUE_WIDTH, Size::Small.height()), Sense::hover());
        let font = FontId::monospace(10.5);
        let shown = fit_label(ui, readout, font.clone(), rect.width());
        ui.painter().text(
            rect.right_center(),
            egui::Align2::RIGHT_CENTER,
            shown,
            font,
            palette::text_muted(),
        );
        slider
    })
    .inner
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
        let original = f64::from(*value);
        let shown = format_unit(original, unit);
        let field = value_box_sized(
            ui,
            vec2(VALUE_WIDTH, ui.spacing().interact_size.y),
            egui::DragValue::new(value)
                .range(range)
                .speed(f64::from(hi - lo) / 300.0)
                .custom_formatter(move |v, _| format_unit(v, unit))
                .custom_parser(keep_unedited(original, shown, move |t| parse_unit(t, unit))),
        );
        slider.union(field)
    })
    .inner
}

/// Pane title for the editor that owns note or clip shortcuts. The focused pane gets a single
/// 6 px focus dot left of its title (its workspace well also gets a focus perimeter).
pub fn editor_heading(ui: &mut Ui, text: &str, active: bool) -> Response {
    let (dot_rect, _) = ui.allocate_exact_size(vec2(6.0, 14.0), Sense::hover());
    let dot = ui.ctx().animate_bool_with_time(
        ui.scope_id().with(("pane_focus_dot", text)),
        active,
        crate::motion::duration(ui.ctx(), 0.12),
    );
    if dot > 0.0 {
        ui.painter()
            .circle_filled(dot_rect.center(), 3.0, role::focus().gamma_multiply(dot));
    } else {
        ui.painter()
            .circle_stroke(dot_rect.center(), 2.5, Stroke::new(1.0, palette::BORDER));
    }
    let text = heading(text).color(if active {
        palette::text()
    } else {
        palette::text_muted()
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
        palette::text()
    } else {
        palette::text_muted()
    };
    let line = if hovered {
        palette::BORDER_STRONG
    } else {
        palette::BORDER
    };
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(radius::SM), palette::bg2());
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
    paint_add_label(painter, rect, text, ink);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A plus and a label, centered together in `rect`, for "add another" rows.
pub fn paint_add_label(painter: &egui::Painter, rect: Rect, text: &str, ink: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), typography::label(), ink);
    let (icon, gap) = (Size::Small.icon(), 6.0);
    let left = rect.center().x - (icon + gap + galley.size().x) / 2.0;
    paint_icon(
        painter,
        Icon::Plus,
        pos2(left + icon / 2.0, rect.center().y),
        icon,
        ink,
    );
    painter.galley(
        pos2(left + icon + gap, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
}

/// Elide one line before combining it with a second, independently readable line.
pub(crate) fn fit_label(ui: &Ui, text: &str, font: FontId, width: f32) -> String {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.));
    let layout = ui.painter().layout_job(job);
    layout
        .rows
        .iter()
        .flat_map(|row| row.glyphs.iter().map(|g| g.chr))
        .collect()
}

/// Section heading in semibold (15 pt Title).
pub fn heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .family(semibold())
        .size(15.0)
        .color(palette::text())
}

/// Small uppercase overline for card and readout sections (`SENDS`, `FILTER`, `TEMPO`).
pub fn micro_heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text.into().to_uppercase())
        .family(semibold())
        .size(10.5)
        .color(palette::text_faint())
}

/// Recessed well visuals for a typed value (`DragValue`) so it reads as a readout rather
/// than a raised picker.
pub fn value_box(ui: &mut Ui, widget: impl Widget) -> Response {
    restyled(ui, |ui| {
        recess_values(ui);
        ui.add(widget)
    })
}

/// Runs `add` with a style of its own. Unlike `Ui::scope` this stays in the same
/// row, so a wrapped toolbar can still move the widget to its next line.
fn restyled<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let style = ui.style().clone();
    let result = add(ui);
    ui.set_style(style);
    result
}

/// A `DragValue` that brings its [`value_box`] look along, for `ui.add` and friends.
pub fn boxed(value: egui::DragValue<'_>) -> impl Widget {
    move |ui: &mut Ui| value_box(ui, value)
}

/// Gives every `DragValue` added to `ui` afterwards the recessed value-box look.
pub fn recess_values(ui: &mut Ui) {
    // The default padding is meant for buttons: it squeezed values out of the middle
    // of a box narrower than its text, and stretched short boxes past their height.
    ui.spacing_mut().button_padding = vec2(6.0, 2.0);
    let w = &mut ui.visuals_mut().widgets;
    w.inactive.weak_bg_fill = palette::bg0();
    w.inactive.bg_stroke = Stroke::new(1.0, palette::BORDER);
    w.inactive.corner_radius = CornerRadius::same(radius::XS);
    w.hovered.weak_bg_fill = palette::bg0();
    w.hovered.bg_stroke = Stroke::new(1.0, palette::BORDER_STRONG);
    w.hovered.corner_radius = CornerRadius::same(radius::XS);
    w.active.weak_bg_fill = palette::bg0();
    w.active.bg_stroke = Stroke::new(1.0, role::accent());
    w.active.corner_radius = CornerRadius::same(radius::XS);
}

/// [`value_box`] at a fixed size.
pub fn value_box_sized(ui: &mut Ui, size: Vec2, widget: impl Widget) -> Response {
    restyled(ui, |ui| {
        recess_values(ui);
        ui.spacing_mut().interact_size = size;
        ui.add_sized(size, widget)
    })
}

/// A framed read-only value (e.g. the current octave).
pub fn readout(ui: &mut Ui, text: &str, min_width: f32) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), typography::label_mono(), palette::text());
    let (rect, response) = ui.allocate_exact_size(
        vec2(
            (galley.size().x + 16.0).max(min_width),
            Size::Small.height(),
        ),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::XS), palette::bg0());
    painter.galley(rect.center() - galley.size() / 2.0, galley, palette::text());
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
            fill: role::accent(),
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
            } else if response.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.primary_down() && i.modifiers.shift)
            {
                if response.dragged() {
                    let delta = response.drag_delta();
                    let movement = if self.vertical {
                        -delta.y / travel_y.span().max(1.0)
                    } else {
                        delta.x / travel_x.span().max(1.0)
                    };
                    *self.value = self.denormalize(self.to_norm(*self.value) + movement / 6.0);
                }
            } else if response.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.primary_down())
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
                remember_slider(&response);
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
                crate::motion::duration(ui.ctx(), 0.09),
            );
            let focus = ui.ctx().animate_bool_with_time(
                response.id.with("focus"),
                enabled && response.has_focus(),
                crate::motion::duration(ui.ctx(), 0.10),
            );
            let painter = &own_painter(ui);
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
                palette::bg0(),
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
                    mix(base, palette::bg1(), 0.6)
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
                            Stroke::new(1.0, palette::text_faint()),
                        );
                    }
                } else {
                    for (a, b) in [
                        (rect.top() + 1.0, rail.top() - 2.0),
                        (rail.bottom() + 2.0, rect.bottom() - 1.0),
                    ] {
                        painter.line_segment(
                            [pos2(p.x, a), pos2(p.x, b)],
                            Stroke::new(1.0, palette::text_faint()),
                        );
                    }
                }
            }
            let thumb = Rect::from_center_size(thumb_pos, thumb_size);
            let thumb_fill = if enabled {
                mix(palette::text_muted(), Color32::WHITE, hover)
            } else {
                palette::bg4()
            };
            painter.rect(
                thumb,
                CornerRadius::same(5),
                thumb_fill,
                Stroke::new(
                    if self.tint.is_some() { 1.5 } else { 1.0 },
                    self.tint.unwrap_or(palette::bg0()),
                ),
                StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(thumb.left() + 2.5, thumb_pos.y),
                    pos2(thumb.right() - 2.5, thumb_pos.y),
                ],
                Stroke::new(1.0, palette::bg0().gamma_multiply(0.6)),
            );
            if focus > 0.0 {
                painter.rect_stroke(
                    thumb.expand(2.0),
                    CornerRadius::same(7),
                    Stroke::new(2.0, role::focus().gamma_multiply(focus)),
                    StrokeKind::Inside,
                );
            }
            if let Some(live) = self.live_value {
                let color = self.tint.unwrap_or(self.fill);
                let live_pos = point_of(live);
                painter.line_segment(
                    if self.vertical {
                        [
                            pos2(rect.left() + 1., live_pos.y),
                            pos2(rect.right() - 1., live_pos.y),
                        ]
                    } else {
                        [
                            pos2(live_pos.x, rect.top() + 1.0),
                            pos2(live_pos.x, rect.bottom() - 1.0),
                        ]
                    },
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

fn remember_slider(response: &Response) {
    response.ctx.data_mut(|data| {
        data.insert_temp(egui::Id::NULL.with("theme_slider_focus"), response.id);
    });
}

type Formatter<'a> = Box<dyn Fn(f64, std::ops::RangeInclusive<usize>) -> String + 'a>;
type Parser<'a> = Box<dyn Fn(&str) -> Option<f64> + 'a>;

/// A themed [`Slider`] with an editable number and an optional caption after
/// it. Showing a value never clamps or rounds it; only an edit does.
#[must_use = "add it with `ui.add(...)`"]
pub struct ValueSlider<'a> {
    value: &'a mut f32,
    range: std::ops::RangeInclusive<f32>,
    text: String,
    label_width: f32,
    suffix: &'static str,
    logarithmic: bool,
    decimals: Option<usize>,
    step: Option<f32>,
    formatter: Option<Formatter<'a>>,
    parser: Option<Parser<'a>>,
}

impl<'a> ValueSlider<'a> {
    pub fn new(value: &'a mut f32, range: std::ops::RangeInclusive<f32>) -> Self {
        Self {
            value,
            range,
            text: String::new(),
            label_width: CAPTION_WIDTH,
            suffix: "",
            logarithmic: false,
            decimals: None,
            step: None,
            formatter: None,
            parser: None,
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    /// Room for the name, so the sliders of a stack with long names still line up.
    pub fn label_width(mut self, width: f32) -> Self {
        self.label_width = width;
        self
    }

    pub fn suffix(mut self, suffix: &'static str) -> Self {
        self.suffix = suffix;
        self
    }

    pub fn logarithmic(mut self, logarithmic: bool) -> Self {
        self.logarithmic = logarithmic;
        self
    }

    pub fn fixed_decimals(mut self, decimals: usize) -> Self {
        self.decimals = Some(decimals);
        self
    }

    pub fn step_by(mut self, step: f32) -> Self {
        self.step = Some(step);
        self
    }

    pub fn custom_formatter(
        mut self,
        formatter: impl Fn(f64, std::ops::RangeInclusive<usize>) -> String + 'a,
    ) -> Self {
        self.formatter = Some(Box::new(formatter));
        self
    }

    pub fn custom_parser(mut self, parser: impl Fn(&str) -> Option<f64> + 'a) -> Self {
        self.parser = Some(Box::new(parser));
        self
    }
}

impl Widget for ValueSlider<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        ui.horizontal(|ui| {
            let (lo, hi) = (*self.range.start(), *self.range.end());
            // The name comes first, as in the inspector: name, slider, value.
            if !self.text.is_empty() {
                caption_in(ui, &self.text, self.label_width);
            }
            let room = ui.available_width() - VALUE_WIDTH - ui.spacing().item_spacing.x;
            let width = ui.spacing().slider_width.min(room.max(40.0));
            let mut moved = *self.value;
            let mut slider = ui.add(
                Slider::new(&mut moved, self.range.clone())
                    .width(width)
                    .logarithmic(self.logarithmic)
                    .label(self.text.as_str()),
            );
            let edited = slider.is_pointer_button_down_on() || slider.has_focus();
            if edited && moved != *self.value {
                *self.value = self.step.map_or(moved, |step| {
                    (lo + ((moved - lo) / step).round() * step).clamp(lo, hi)
                });
            } else {
                slider.flags.remove(egui::response::Flags::CHANGED);
            }
            let speed = f64::from(self.step.unwrap_or_else(|| {
                if self.logarithmic {
                    (self.value.abs() * 0.01).max((hi - lo) * 1.0e-5)
                } else {
                    (hi - lo) / 300.0
                }
            }));
            let mut field = egui::DragValue::new(self.value)
                .range(self.range)
                .clamp_existing_to_range(false)
                .speed(speed)
                .suffix(self.suffix);
            field = match self.decimals {
                Some(decimals) => field.fixed_decimals(decimals),
                None => field.max_decimals(3),
            };
            if let Some(formatter) = self.formatter {
                field = field.custom_formatter(formatter);
            }
            if let Some(parser) = self.parser {
                field = field.custom_parser(parser);
            }
            let field = ui
                .scope(|ui| {
                    recess_values(ui);
                    ui.add(field)
                })
                .inner;
            slider.union(field)
        })
        .inner
    }
}

/// Gives every egui `ComboBox` added to `ui` afterwards the look of [`Dropdown`].
pub fn recess_pickers(ui: &mut Ui) {
    let rest = Button::new("").kind(Kind::Field).look(true, 0.0, 0.0);
    let lit = Button::new("").kind(Kind::Field).look(true, 1.0, 0.0);
    let w = &mut ui.visuals_mut().widgets;
    w.inactive.weak_bg_fill = rest.fill;
    w.inactive.bg_stroke.color = rest.border;
    w.hovered.bg_stroke.color = lit.border;
    for state in [&mut w.hovered, &mut w.active, &mut w.open] {
        state.weak_bg_fill = lit.fill;
    }
}

/// `ComboBox::show_ui`, drawn like [`Dropdown`]. For pickers that need egui's
/// scrolling list or attached label.
pub trait PickerExt {
    fn show_picker<R>(
        self,
        ui: &mut Ui,
        content: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<Option<R>>;
}

impl PickerExt for egui::ComboBox<'_> {
    fn show_picker<R>(
        self,
        ui: &mut Ui,
        content: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<Option<R>> {
        restyled(ui, |ui| {
            recess_pickers(ui);
            self.icon(combo_icon).show_ui(ui, content)
        })
    }
}

/// The filled triangle egui draws on a `ComboBox`, replaced by the chevron of
/// [`Dropdown`].
pub fn combo_icon(ui: &Ui, rect: Rect, visuals: &egui::style::WidgetVisuals, _open: bool) {
    paint_icon(
        ui.painter(),
        Icon::ChevronDown,
        rect.center(),
        7.0,
        visuals.text_color(),
    );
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
    ctx.data(|data| data.get_temp::<egui::Id>(egui::Id::NULL.with("theme_slider_focus")))
        == Some(focused)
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
        Icon::Link => {
            for x in [-0.22, 0.22] {
                painter.rect_stroke(
                    Rect::from_center_size(p(x, 0.0), vec2(0.56, 0.42) * size),
                    size * 0.21,
                    thin,
                    egui::StrokeKind::Middle,
                );
            }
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
        Icon::ChevronLeft => {
            painter.add(egui::Shape::line(
                vec![p(0.2, -0.42), p(-0.22, 0.0), p(0.2, 0.42)],
                thin,
            ));
        }
        Icon::ChevronRight => {
            painter.add(egui::Shape::line(
                vec![p(-0.2, -0.42), p(0.22, 0.0), p(-0.2, 0.42)],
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
        Icon::MonitorOff => {
            paint_icon(painter, Icon::Monitor, center, size, color);
            painter.line_segment([p(-0.42, 0.46), p(0.42, -0.46)], Stroke::new(1.6, color));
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
            // Left-sidebar panel: a window outline with its left third filled. The
            // panel and keyboard glyphs sit side by side in the top bar, so each
            // keeps one bold, distinct shape (and a little more size) instead of
            // fine detail that blurs at 13 px.
            let size = size * 1.15;
            let r = Rect::from_center_size(center, vec2(size * 0.95, size * 0.78));
            painter.rect_stroke(r, 2.0, thin, StrokeKind::Inside);
            let split_x = r.left() + r.width() * 0.36;
            let sidebar = Rect::from_min_max(
                pos2(r.left() + 1.0, r.top() + 1.0),
                pos2(split_x, r.bottom() - 1.0),
            );
            painter.rect_filled(sidebar, 1.0, color);
        }
        Icon::Piano => {
            // Mini piano: white-key divisions full height, two black keys hanging
            // from the top edge between the white keys.
            let size = size * 1.15;
            let p = |dx: f32, dy: f32| center + vec2(dx * size, dy * size);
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

/// `1 track` / `3 tracks`, for status text.
pub fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests;
