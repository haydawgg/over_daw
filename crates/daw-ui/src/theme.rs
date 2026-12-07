//! OverDAW design system: color tokens, typography, and the button/toggle/segmented/tab
//! widgets every pane uses, with painted vector icons and short eased state transitions.
//!
//! Rules of thumb:
//! - One **Primary** button per view (the action the view exists for).
//! - **Secondary** for ordinary actions, **Ghost** inside toolbars, **Danger** for
//!   destructive actions (red appears on hover / focus, not at rest).
//! - Toggles always show a frame, on or off. Each on-state color has exactly one meaning
//!   (see [`role`]).
//! - Heights come from [`Size`] (20 / 24 / 32 pt); radii from the same scale.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, FontId, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, Vec2, Widget, pos2, vec2,
};

/// Surface and text colors (cool navy ramp).
pub mod palette {
    use eframe::egui::Color32;

    /// Window background behind panels.
    pub const BG0: Color32 = Color32::from_rgb(12, 15, 21);
    /// Panels.
    pub const BG1: Color32 = Color32::from_rgb(19, 23, 31);
    /// Raised surfaces: dialogs, menus, segmented tracks.
    pub const BG2: Color32 = Color32::from_rgb(27, 32, 43);
    /// Controls at rest.
    pub const BG3: Color32 = Color32::from_rgb(36, 43, 56);
    /// Controls on hover.
    pub const BG4: Color32 = Color32::from_rgb(47, 56, 72);
    /// Hairlines and control borders.
    pub const BORDER: Color32 = Color32::from_rgb(54, 63, 80);
    /// Borders on hover / emphasis.
    pub const BORDER_STRONG: Color32 = Color32::from_rgb(84, 96, 118);
    /// Primary text.
    pub const TEXT: Color32 = Color32::from_rgb(228, 233, 241);
    /// Secondary text and labels (≥ 7:1 on BG1).
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(160, 170, 188);
    /// Hints and disabled text (≥ 4.5:1 on BG0 through BG3).
    pub const TEXT_FAINT: Color32 = Color32::from_rgb(136, 146, 164);
    /// Text on light fills (amber, gold, teal).
    pub const TEXT_ON_LIGHT: Color32 = Color32::from_rgb(16, 19, 25);
}

/// One color per meaning.
pub mod role {
    use eframe::egui::Color32;

    /// Selection, focus, and primary actions.
    pub const ACCENT: Color32 = Color32::from_rgb(44, 108, 224);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(60, 124, 236);
    /// Record arm and recording.
    pub const RECORD: Color32 = Color32::from_rgb(206, 44, 54);
    /// Mute (magenta-rose: a different hue from record red).
    pub const MUTE: Color32 = Color32::from_rgb(214, 96, 190);
    /// Solo.
    pub const SOLO: Color32 = Color32::from_rgb(245, 160, 40);
    /// Transport loop.
    pub const LOOP: Color32 = Color32::from_rgb(232, 204, 92);
    /// Input monitoring.
    pub const MONITOR: Color32 = Color32::from_rgb(56, 196, 168);
    /// Metronome.
    pub const METRONOME: Color32 = Color32::from_rgb(150, 122, 250);
    /// Playing transport.
    pub const PLAY: Color32 = Color32::from_rgb(70, 196, 118);
    /// Destructive actions.
    pub const DANGER: Color32 = Color32::from_rgb(222, 72, 72);
    /// Audio online indicator.
    pub const ONLINE: Color32 = Color32::from_rgb(70, 196, 118);
    /// Keyboard focus ring, the same everywhere (buttons, clips, rulers).
    pub const FOCUS: Color32 = ACCENT_HOVER;
    /// Live numeric displays: playhead, timecode, master level.
    pub const DISPLAY: Color32 = Color32::from_rgb(132, 226, 255);
    /// Where a dragged file or clip will land.
    pub const DROP_TARGET: Color32 = PLAY;
}

/// Font family for semibold UI text (falls back to the regular face).
pub fn semibold() -> FontFamily {
    FontFamily::Name("ui-semibold".into())
}

fn medium() -> FontFamily {
    FontFamily::Name("ui-medium".into())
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
    // Numbers (timecode, dB, BPM, values) use a true fixed-width face so they don't
    // jitter as they change. JetBrains Mono's no-ligature cut sits better beside Inter
    // than egui's default Hack; Hack and the rest stay behind it as glyph fallbacks.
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
            FontId::new(11.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        ),
        (TextStyle::Heading, FontId::new(15.0, semibold())),
        (
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        ),
    ]
    .into();

    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = BG1;
    v.window_fill = BG2;
    v.faint_bg_color = BG2;
    v.extreme_bg_color = BG0;
    v.text_edit_bg_color = Some(BG0);
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.weak_text_color = Some(TEXT_FAINT);
    v.hyperlink_color = role::ACCENT_HOVER;
    v.error_fg_color = Color32::from_rgb(255, 120, 120);
    v.warn_fg_color = role::SOLO;
    v.selection.bg_fill = role::ACCENT;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.55 };
    v.slider_trailing_fill = true;

    let widget = |weak_bg: Color32, bg: Color32, border: Color32, fg: Color32, expansion: f32| {
        WidgetVisuals {
            bg_fill: bg,
            weak_bg_fill: weak_bg,
            bg_stroke: Stroke::new(1.0, border),
            corner_radius: CornerRadius::same(6),
            fg_stroke: Stroke::new(1.0, fg),
            expansion,
        }
    };
    v.widgets.noninteractive = widget(BG2, BG1, BORDER, TEXT_MUTED, 0.0);
    // `bg_fill` paints slider rails and checkbox wells: a recessed dark track that reads
    // on every surface. `weak_bg_fill` paints egui's own framed widgets, which here are
    // editable values (DragValue, slider value boxes, combo boxes): recessed like the
    // read-only readouts, so they don't pass for the raised `theme::Button`s beside them.
    v.widgets.inactive = widget(BG0, BG0, BORDER, TEXT, 0.0);
    v.widgets.hovered = widget(BG4, BG0, BORDER_STRONG, Color32::WHITE, 0.0);
    // Pressed: darker and one point smaller, so it reads as pushed in.
    v.widgets.active = widget(BG2, BG2, role::ACCENT, Color32::WHITE, -1.0);
    v.widgets.open = widget(BG3, BG3, role::ACCENT, Color32::WHITE, 0.0);

    let s = &mut style.spacing;
    s.item_spacing = vec2(6.0, 6.0);
    s.button_padding = vec2(10.0, 4.0);
    s.interact_size = vec2(40.0, 24.0);
    s.menu_margin = egui::Margin::same(6);
    s.window_margin = egui::Margin::same(14);
    s.slider_rail_height = 4.0;
    style.drag_value_text_style = egui::TextStyle::Monospace;
    style.animation_time = 0.12;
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
            Self::Large => 15.0,
        }
    }

    /// Horizontal padding grows with the button, so large actions don't look cramped.
    const fn pad(self) -> f32 {
        match self {
            Self::Small => 7.0,
            Self::Medium => 10.0,
            Self::Large => 14.0,
        }
    }

    const fn radius(self) -> u8 {
        match self {
            Self::Small => 4,
            Self::Medium => 6,
            Self::Large => 8,
        }
    }

    const fn icon(self) -> f32 {
        match self {
            Self::Small => 10.0,
            Self::Medium => 12.0,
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
    Help,
    Window,
    Alert,
    /// Speaker: input monitoring.
    Monitor,
    /// Breakpoint curve: automation lanes.
    Automation,
}

/// A themed button, toggle, or icon button.
#[must_use = "add it with `ui.add(...)`"]
pub struct Button {
    text: String,
    icon: Option<Icon>,
    kind: Kind,
    size: Size,
    min_width: f32,
    toggle: Option<(bool, Color32, OnStyle)>,
    /// Play↔pause morph amount for [`Icon::Play`] (0 = play, 1 = pause).
    morph: Option<f32>,
    /// 0..=1 glow added on top of the fill (recording pulse, count-in beat).
    glow: f32,
    tooltip: Option<String>,
    accessible_label: Option<String>,
    chevron: bool,
}

impl Button {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            kind: Kind::Secondary,
            size: Size::Medium,
            min_width: 0.0,
            toggle: None,
            morph: None,
            glow: 0.0,
            tooltip: None,
            accessible_label: None,
            chevron: false,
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

    /// Adds a ▾ chevron (for buttons that open a menu).
    pub fn menu(mut self) -> Self {
        self.chevron = true;
        self
    }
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
        let rest = match (self.toggle, self.kind) {
            (Some((true, color, OnStyle::Solid)), _) => Look {
                fill: color,
                border: color,
                text: text_on(color),
            },
            (Some((true, color, OnStyle::Tint)), _) => Look {
                fill: mix(BG3, color, 0.22),
                border: mix(BORDER, color, 0.6),
                text: mix(TEXT, color, 0.45),
            },
            (Some((false, _, _)), _) | (None, Kind::Secondary) => Look {
                fill: BG3,
                border: BORDER,
                text: TEXT,
            },
            (None, Kind::Primary) => Look {
                fill: role::ACCENT,
                border: role::ACCENT,
                text: Color32::WHITE,
            },
            (None, Kind::Ghost) => Look {
                fill: Color32::TRANSPARENT,
                border: Color32::TRANSPARENT,
                text: TEXT_MUTED,
            },
            (None, Kind::Danger) => Look {
                fill: BG3,
                border: BORDER,
                text: Color32::from_rgb(255, 150, 150),
            },
        };
        if !enabled {
            return Look {
                fill: if rest.fill == Color32::TRANSPARENT {
                    rest.fill
                } else {
                    mix(rest.fill, BG1, 0.55)
                },
                border: mix(rest.border, BG1, 0.6),
                text: mix(rest.text, BG1, 0.55),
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
                border: mix(color, Color32::WHITE, 0.3),
                text: rest.text,
            },
            (None, Kind::Primary) => Look {
                fill: mix(role::ACCENT, BG1, 0.16),
                border: role::ACCENT_HOVER,
                text: Color32::WHITE,
            },
            (None, Kind::Danger) => Look {
                fill: mix(role::DANGER, BG1, 0.2),
                border: role::DANGER,
                text: Color32::WHITE,
            },
            (None, Kind::Ghost) => Look {
                fill: BG3,
                border: Color32::TRANSPARENT,
                text: TEXT,
            },
            _ => Look {
                fill: mix(rest.fill, BG4, 0.85),
                border: BORDER_STRONG,
                text: Color32::WHITE,
            },
        };
        let mut look = Look {
            fill: mix(rest.fill, hovered.fill, hover),
            border: mix(rest.border, hovered.border, hover),
            text: mix(rest.text, hovered.text, hover),
        };
        // Pressed: darken toward the panel.
        let press_darkening = if look.text == TEXT_ON_LIGHT {
            0.08
        } else {
            0.28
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
        let icon_w = if self.icon.is_some() {
            size.icon()
        } else {
            0.0
        };
        let gap = 6.0;
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let mut content_w = icon_w + text_w;
        if self.icon.is_some() && galley.is_some() {
            content_w += gap;
        }
        if self.chevron {
            content_w += gap + 7.0;
        }
        let icon_only = galley.is_none() && self.icon.is_some();
        let width = if icon_only {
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
                0.05,
            );
            let look = self.look(enabled, hover, press);
            let rect_drawn = rect.shrink(press);
            let radius = CornerRadius::same(size.radius());
            let painter = ui.painter();
            painter.rect(
                rect_drawn,
                radius,
                look.fill,
                Stroke::new(1.0, look.border),
                StrokeKind::Inside,
            );
            if self.glow > 0.0 {
                let glow_color = self.toggle.map_or(role::ACCENT, |(_, color, _)| color);
                let glow = mix(glow_color, Color32::WHITE, 0.6).gamma_multiply(self.glow);
                painter.rect_stroke(
                    rect_drawn,
                    radius,
                    Stroke::new(2.0, glow),
                    StrokeKind::Inside,
                );
            }
            if response.has_focus() {
                painter.rect_stroke(
                    rect.expand(2.0),
                    CornerRadius::same(size.radius() + 2),
                    Stroke::new(2.0, role::ACCENT_HOVER),
                    StrokeKind::Inside,
                );
            }

            let mut x = rect.center().x - content_w / 2.0;
            let cy = rect.center().y + 0.5 * press;
            if let Some(icon) = self.icon {
                let center = pos2(x + icon_w / 2.0, cy);
                match (icon, self.morph) {
                    (Icon::Play, Some(t)) => {
                        paint_play_pause(painter, center, icon_w, look.text, t)
                    }
                    _ => paint_icon(painter, icon, center, icon_w, look.text),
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

/// Segmented control: one frame, equal-height segments, the chosen one filled.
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
    let pad = size.pad() - 2.0;
    let seg_w: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * pad).collect();
    let total: f32 = seg_w.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, size.height()), Sense::hover());
    let painter = ui.painter_at(rect.expand(1.0));
    let radius = CornerRadius::same(size.radius());
    painter.rect(
        rect,
        radius,
        palette::BG2,
        Stroke::new(1.0, palette::BORDER),
        StrokeKind::Inside,
    );
    let base_id = ui.scope_id().with(("segmented", id_salt));
    let mut changed = false;
    let mut x = rect.left() + 2.0;
    for (index, ((option, label), galley)) in options.iter().zip(galleys).enumerate() {
        let seg = Rect::from_min_size(
            pos2(x, rect.top() + 2.0),
            vec2(seg_w[index], rect.height() - 4.0),
        );
        x += seg_w[index];
        let mut response = ui.interact(seg, base_id.with(index), Sense::click());
        if let Some(tip) = tips.get(index).filter(|tip| !tip.is_empty()) {
            response = response.on_hover_text(*tip);
        }
        let selected = *value == *option;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, *label)
        });
        if response.clicked() && !selected {
            *value = *option;
            changed = true;
        }
        let hover = ui.ctx().animate_bool_with_time(
            response.id.with("hover"),
            response.hovered() && !selected,
            0.09,
        );
        let fill = if selected {
            role::ACCENT
        } else {
            mix(Color32::TRANSPARENT, palette::BG4, hover)
        };
        let seg_radius = CornerRadius::same(size.radius().saturating_sub(2));
        painter.rect_filled(seg, seg_radius, fill);
        if response.has_focus() {
            painter.rect_stroke(
                seg,
                seg_radius,
                Stroke::new(2.0, role::ACCENT_HOVER),
                StrokeKind::Inside,
            );
        }
        let text = if selected {
            Color32::WHITE
        } else {
            mix(palette::TEXT_MUTED, palette::TEXT, hover)
        };
        painter.galley(seg.center() - galley.size() / 2.0, galley, text);
        if response.hovered() && !selected {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    changed
}

/// Underlined tab strip. Returns `true` when the value changed.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (index, (option, label)) in options.iter().enumerate() {
            let selected = *value == *option;
            let galley = ui.painter().layout_no_wrap(
                (*label).to_owned(),
                FontId::new(13.0, semibold()),
                Color32::PLACEHOLDER,
            );
            let (rect, response) =
                ui.allocate_exact_size(vec2(galley.size().x + 24.0, 30.0), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Tab, true, selected, *label)
            });
            if response.clicked() && !selected {
                *value = *option;
                changed = true;
            }
            let hover = ui.ctx().animate_bool_with_time(
                ui.scope_id().with(("tab", index, "hover")),
                response.hovered(),
                0.09,
            );
            let underline = ui.ctx().animate_bool_with_time(
                ui.scope_id().with(("tab", index, "on")),
                selected,
                0.14,
            );
            let painter = ui.painter();
            if hover > 0.0 && !selected {
                painter.rect_filled(
                    rect.shrink2(vec2(0.0, 3.0)),
                    6.0,
                    palette::BG3.gamma_multiply(hover),
                );
            }
            let text = if selected {
                palette::TEXT
            } else {
                mix(palette::TEXT_MUTED, palette::TEXT, hover)
            };
            painter.galley(
                rect.center() - galley.size() / 2.0 - vec2(0.0, 1.0),
                galley,
                text,
            );
            if underline > 0.0 {
                let w = (rect.width() - 16.0) * underline;
                let bar = Rect::from_center_size(
                    pos2(rect.center().x, rect.bottom() - 1.5),
                    vec2(w, 3.0),
                );
                painter.rect_filled(bar, 1.5, role::ACCENT);
            }
            if response.has_focus() {
                painter.rect_stroke(
                    rect,
                    6.0,
                    Stroke::new(2.0, role::ACCENT_HOVER),
                    StrokeKind::Inside,
                );
            }
            if response.hovered() && !selected {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
    });
    changed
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

/// Muted caption placed before a control ("Snap", "Range", …).
pub fn caption(ui: &mut Ui, text: &str) -> Response {
    ui.label(
        egui::RichText::new(text)
            .size(12.0)
            .color(palette::TEXT_MUTED),
    )
}

/// Caption in a fixed-width column so a stack of rows lines up.
pub fn caption_fixed(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(72.0, Size::Small.height()), Sense::hover());
    ui.painter().text(
        pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        FontId::new(12.0, FontFamily::Proportional),
        palette::TEXT_MUTED,
    );
}

/// A row with a fixed-width caption on the left and the control filling the rest.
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

/// A parameter row: caption, slider, and a fixed-width value box that shows units and
/// accepts typed values. Returns the union of slider and value box responses.
pub fn param(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: Unit,
    logarithmic: bool,
) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, label);
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_WIDTH - 2.0 * gap).max(48.0);
        let (lo, hi) = (*range.start(), *range.end());
        let slider = ui.add(
            egui::Slider::new(value, range.clone())
                .logarithmic(logarithmic)
                .show_value(false),
        );
        let field = ui.add_sized(
            [VALUE_WIDTH, ui.spacing().interact_size.y],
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

pub fn labeled(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    ui.horizontal(|ui| {
        caption_fixed(ui, text);
        ui.spacing_mut().slider_width = (ui.available_width() - 62.0).max(48.0);
        add(ui)
    })
    .inner
}

/// Highlight the editor that owns note or clip shortcuts.
pub fn editor_heading(ui: &mut Ui, text: &str, active: bool) -> Response {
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
    if active {
        let rect = response.rect;
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(2.0, role::ACCENT_HOVER),
        );
    }
    response
}

/// Outlines the editor pane that owns note or clip shortcuts, so it's obvious where
/// Delete, Ctrl+C, and the arrow keys will act. Call last, over the pane's content.
/// `top` is where the pane started in `ui` (its cursor before drawing).
pub fn pane_focus_frame(ui: &Ui, top: f32, active: bool) {
    if active {
        let used = ui.min_rect();
        ui.painter().line_segment(
            [egui::pos2(used.left(), top), egui::pos2(used.right(), top)],
            Stroke::new(2.0, role::ACCENT_HOVER),
        );
    }
}

/// Section heading in semibold.
pub fn heading(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .family(semibold())
        .size(13.0)
        .color(palette::TEXT)
}

/// A framed read-only value (e.g. the current octave).
pub fn readout(ui: &mut Ui, text: &str, min_width: f32) -> Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(12.0, FontFamily::Monospace),
        palette::TEXT,
    );
    let (rect, response) = ui.allocate_exact_size(
        vec2(
            (galley.size().x + 16.0).max(min_width),
            Size::Small.height(),
        ),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect(
        rect,
        6.0,
        palette::BG0,
        Stroke::new(1.0, palette::BORDER),
        StrokeKind::Inside,
    );
    painter.galley(rect.center() - galley.size() / 2.0, galley, palette::TEXT);
    response
}

/// Paints the play triangle morphing into pause bars (`t` 0 → 1).
pub fn paint_play_pause(painter: &egui::Painter, center: Pos2, size: f32, color: Color32, t: f32) {
    let p = |x: f32, y: f32| center + vec2(x, y) * size;
    let lerp = |a: (f32, f32), b: (f32, f32)| p(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    // Left half of the triangle → left bar.
    let left = vec![
        lerp((-0.4, -0.5), (-0.42, -0.5)),
        lerp((0.06, -0.24), (-0.1, -0.5)),
        lerp((0.06, 0.24), (-0.1, 0.5)),
        lerp((-0.4, 0.5), (-0.42, 0.5)),
    ];
    // Right half of the triangle → right bar.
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
                Rect::from_center_size(center, Vec2::splat(size * 0.82)),
                1.5,
                color,
            );
        }
        Icon::Record => {
            painter.circle_filled(center, size * 0.42, color);
        }
        Icon::Loop => {
            // Two-arrow "repeat" glyph: top run to the right, bottom run to the left.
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
    }
}

/// 0..=1 brightness of a once-per-second pulse (for "recording").
pub fn pulse(ctx: &egui::Context, hz: f64) -> f32 {
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    let t = ctx.input(|i| i.time) * hz;
    (0.5 + 0.5 * (t * std::f64::consts::TAU).cos()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_colors_meet_wcag_aa_on_the_surfaces_they_sit_on() {
        use palette::*;
        for bg in [BG0, BG1, BG2, BG3] {
            assert!(
                contrast(TEXT_FAINT, bg) >= 4.5,
                "faint on {bg:?}: {}",
                contrast(TEXT_FAINT, bg)
            );
        }
        for bg in [BG0, BG1, BG2, BG3, BG4] {
            assert!(contrast(TEXT_MUTED, bg) >= 4.5, "muted on {bg:?}");
            assert!(contrast(TEXT, bg) >= 7.0, "text on {bg:?}");
        }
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
        // Every formatted value reads back.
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
            contrast(Color32::WHITE, role::ACCENT) >= 4.5,
            "{}",
            contrast(Color32::WHITE, role::ACCENT)
        );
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
}
