//! The start screen: what to make, recent projects and the audio device.
//!
//! It opens at launch (File > Start Screen… brings it back) once the audio
//! setup and recovery dialogs are out of the way, so a first run goes "set up
//! audio, then pick what to make". Every choice goes through
//! [`DawApp::request_project_action`], so unsaved work is never lost.

use std::path::PathBuf;

use eframe::egui::{self, Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::DawApp;
use crate::demo::Starter;
use crate::modal_focus::Modal;
use crate::project_files::{FilePicker, ProjectAction};
use crate::theme::{self, palette, role};

/// What the start screen asked for this frame.
#[derive(Debug, PartialEq)]
enum Choice {
    Starter(Starter),
    Empty,
    Demo,
    Open,
    Recent(PathBuf),
    Shortcuts,
    Palette,
    AudioSettings,
}

/// One coloured clip in a card's preview: row, start and end (0..1), colour.
type Lane = (usize, f32, f32, Color32);

fn lanes(starter: Option<Starter>) -> Vec<Lane> {
    match starter {
        Some(Starter::Beat) => vec![
            (0, 0.02, 0.98, role::MUTE),
            (1, 0.02, 0.98, role::PLAY),
            (2, 0.02, 0.45, role::MONITOR),
        ],
        Some(Starter::Song) => vec![
            (0, 0.02, 0.98, role::METRONOME),
            (1, 0.22, 0.98, role::PLAY),
            (2, 0.22, 0.98, role::MUTE),
        ],
        Some(Starter::Record) => vec![(1, 0.02, 0.98, role::SOLO)],
        None => vec![(1, 0.02, 0.3, role::ACCENT)],
    }
}

/// A large clickable card: a small arrangement preview, title, detail and summary.
fn card(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    title: &str,
    detail: &str,
    summary: &str,
    lanes: &[Lane],
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hot = response.hovered() || response.has_focus();
    let painter = ui.painter();
    painter.rect_filled(rect, 12.0, if hot { palette::BG2 } else { palette::CARD });
    painter.rect_stroke(
        rect,
        12.0,
        Stroke::new(
            1.0,
            if hot {
                role::ACCENT
            } else {
                palette::BORDER_STRONG
            },
        ),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(16.0);
    let preview = Rect::from_min_size(inner.min, vec2(inner.width(), 58.0));
    painter.rect_filled(preview, 8.0, palette::BG0);
    for &(row, from, to, color) in lanes {
        let top = preview.top() + 7.0 + row as f32 * 16.0;
        let lane = Rect::from_min_max(
            pos2(egui::lerp(preview.x_range(), from), top),
            pos2(egui::lerp(preview.x_range(), to), top + 12.0),
        );
        painter.rect_filled(lane, 3.0, theme::mix(palette::BG1, color, 0.35));
        painter.rect_stroke(lane, 3.0, Stroke::new(1.0, color), StrokeKind::Inside);
    }
    let mut y = preview.bottom() + 12.0;
    let title = painter.layout_no_wrap(
        title.to_owned(),
        FontId::new(16.0, theme::semibold()),
        palette::TEXT,
    );
    let detail = painter.layout_no_wrap(
        detail.to_owned(),
        FontId::monospace(11.0),
        palette::TEXT_MUTED,
    );
    let title_h = title.size().y;
    painter.galley(pos2(inner.left(), y), title, palette::TEXT);
    y += title_h + 3.0;
    let detail_h = detail.size().y;
    painter.galley(pos2(inner.left(), y), detail, palette::TEXT_MUTED);
    y += detail_h + 8.0;
    let summary = painter.layout(
        summary.to_owned(),
        FontId::proportional(13.0),
        palette::TEXT_MUTED,
        inner.width(),
    );
    painter.galley(pos2(inner.left(), y), summary, palette::TEXT_MUTED);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl DawApp {
    /// The start screen is waiting to show and nothing more urgent is up.
    pub(crate) fn start_screen_visible(&self) -> bool {
        self.layout.show_start && !self.layout.show_audio_settings && !self.files.modal_open()
    }

    pub(super) fn draw_start_screen(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.start_screen_visible() {
            return;
        }
        let mut choice = None;
        let screen = ctx.content_rect();
        let width = (screen.width() - 80.0).clamp(560.0, 980.0);
        let recent: Vec<PathBuf> = self.doc.recent.iter().take(6).cloned().collect();
        let audio = self.audio.host.as_ref().map(|host| {
            format!(
                "{} · {:.1} kHz",
                host.device_name,
                f64::from(host.sample_rate) / 1000.0
            )
        });
        let mut at_launch = self.layout.start_at_launch;
        let modal = egui::Modal::new(egui::Id::unique("start_screen")).show(ctx, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("What are you making?")
                            .font(FontId::new(24.0, theme::semibold()))
                            .color(palette::TEXT),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Pick a starting point. Each one is an ordinary project you can change completely.",
                        )
                        .color(palette::TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if ui
                        .add(theme::Button::new("Audio & MIDI Settings").small())
                        .clicked()
                    {
                        choice = Some(Choice::AudioSettings);
                    }
                    let (dot, text) = match &audio {
                        Some(text) => (role::ONLINE, text.as_str()),
                        None => (role::DANGER, "No audio output"),
                    };
                    ui.label(egui::RichText::new(text).size(12.0).color(palette::TEXT_MUTED));
                    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, dot);
                });
            });
            ui.add_space(18.0);
            egui::ScrollArea::vertical()
                .max_height((screen.height() - 165.).max(100.))
                .show(ui, |ui| {
                    let width = ui.available_width().min(width);
                    let side = if width >= 820.0 { 280.0 } else { 0.0 };
                    let gap = 14.0;
                    let grid_w = width - side - if side > 0.0 { 24.0 } else { 0.0 };
                    let card_size = vec2((grid_w - gap) / 2.0, 212.0);
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(grid_w);
                            let mut cards: Vec<Option<Starter>> =
                                Starter::ALL.into_iter().map(Some).collect();
                            cards.push(None);
                            for row in cards.chunks(2) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for starter in row {
                                        let (title, detail, summary) = match starter {
                                            Some(s) => (s.title(), s.detail(), s.summary()),
                                            None => (
                                                "Empty project",
                                                "120 BPM · 4/4",
                                                "One instrument track and nothing else.",
                                            ),
                                        };
                                        let resp = card(
                                            ui,
                                            card_size,
                                            title,
                                            detail,
                                            summary,
                                            &lanes(*starter),
                                        );
                                        if resp.clicked() {
                                            choice = Some(match starter {
                                                Some(s) => Choice::Starter(*s),
                                                None => Choice::Empty,
                                            });
                                        }
                                    }
                                });
                                ui.add_space(gap);
                            }
                        });
                        if side > 0.0 {
                            ui.add_space(24.0 - ui.spacing().item_spacing.x);
                            ui.vertical(|ui| {
                                ui.set_width(side);
                                ui.horizontal(|ui| {
                                    ui.label(theme::micro_heading("Recent"));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.add(theme::Button::new("Open…").small()).clicked() {
                                                choice = Some(Choice::Open);
                                            }
                                        },
                                    );
                                });
                                ui.add_space(6.0);
                                if recent.is_empty() {
                                    ui.label(
                                        egui::RichText::new(
                                            "Projects you open or save will appear here.",
                                        )
                                        .color(palette::TEXT_MUTED),
                                    );
                                }
                                for path in &recent {
                                    let name = path
                                        .file_stem()
                                        .map_or_else(|| path.display().to_string(), |s| {
                                            s.to_string_lossy().into_owned()
                                        });
                                    let folder = path
                                        .parent()
                                        .map(|p| p.display().to_string())
                                        .unwrap_or_default();
                                    let resp = ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(&name).strong().color(palette::TEXT),
                                            )
                                            .frame(false)
                                            .truncate(),
                                        )
                                        .on_hover_text(path.display().to_string());
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(folder)
                                                .size(11.0)
                                                .color(palette::TEXT_FAINT),
                                        )
                                        .truncate(),
                                    );
                                    ui.add_space(6.0);
                                    if resp.clicked() {
                                        choice = Some(Choice::Recent(path.clone()));
                                    }
                                }
                            });
                        }
                    });
                });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("New here?").color(palette::TEXT_MUTED));
                if ui.link("Open the demo song").clicked() {
                    choice = Some(Choice::Demo);
                }
                if ui.link("Keyboard shortcuts").clicked() {
                    choice = Some(Choice::Shortcuts);
                }
                let find = crate::CommandId::FindCommand.hint(ui.ctx(), "Find a command");
                if ui.link(find).clicked() {
                    choice = Some(Choice::Palette);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut at_launch, "Show at launch");
                });
            });
        });
        self.layout.start_at_launch = at_launch;
        if self.focus.modal_should_close(&modal, Modal::Start) {
            self.layout.show_start = false;
        }
        if let Some(choice) = choice {
            self.apply_start_choice(choice, ui_time);
        }
    }

    fn apply_start_choice(&mut self, choice: Choice, ui_time: f64) {
        self.layout.show_start = false;
        match choice {
            Choice::Starter(starter) => {
                self.request_project_action(ProjectAction::Starter(starter), ui_time)
            }
            Choice::Empty => self.request_project_action(ProjectAction::New, ui_time),
            Choice::Demo => self.request_project_action(ProjectAction::Demo, ui_time),
            Choice::Recent(path) => self.request_project_action(ProjectAction::Open(path), ui_time),
            Choice::Open => self.files.picker = Some(FilePicker::OpenProject),
            Choice::Shortcuts => self.layout.show_shortcuts = true,
            Choice::Palette => self.palette.open(),
            Choice::AudioSettings => {
                // Back to the start screen once the settings close.
                self.layout.show_start = true;
                self.layout.show_audio_settings = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_points_replace_the_project_and_close_the_screen() {
        let mut app = DawApp::new();
        app.layout.show_start = true;
        assert!(app.start_screen_visible());
        app.apply_start_choice(Choice::Starter(Starter::Beat), 0.0);
        assert!(!app.layout.show_start);
        assert_eq!(app.project.tracks[0].name, "Drums");
        assert!(
            app.pattern_target().is_some(),
            "the beat opens on its step pattern"
        );
        assert!(
            !app.undo.history.can_undo(),
            "a fresh project has no history"
        );
    }

    #[test]
    fn a_starting_point_never_discards_unsaved_work() {
        let mut app = DawApp::new();
        app.doc.dirty = true;
        let before = app.project.tracks.len();
        app.apply_start_choice(Choice::Starter(Starter::Song), 0.0);
        assert_eq!(app.project.tracks.len(), before, "nothing replaced yet");
        assert!(matches!(
            app.files.pending_action,
            Some(ProjectAction::Starter(Starter::Song))
        ));
    }

    #[test]
    fn the_screen_waits_for_audio_setup_and_comes_back_after_settings() {
        let mut app = DawApp::new();
        app.layout.show_start = true;
        app.layout.show_audio_settings = true;
        assert!(!app.start_screen_visible(), "audio setup comes first");
        app.layout.show_audio_settings = false;
        app.apply_start_choice(Choice::AudioSettings, 0.0);
        assert!(app.layout.show_start && app.layout.show_audio_settings);
        assert!(!app.start_screen_visible());
    }

    #[test]
    fn compact_starter_header_and_footer_are_in_bounds() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.layout.show_start = true;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960., 540.));
        let mut visible = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| app.draw_start_screen(ui.ctx(), 0.),
            );
            out.textures_delta.clear();
            visible = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t)
                        if screen
                            .intersect(s.clip_rect)
                            .contains_rect(t.visual_bounding_rect()) =>
                    {
                        Some(t.galley.text().to_owned())
                    }
                    _ => None,
                })
                .collect();
        }
        for title in [
            "What are you making?",
            "Open the demo song",
            "Show at launch",
        ] {
            assert!(
                visible.iter().any(|v| v == title),
                "missing {title}: {visible:?}"
            );
        }
    }
    #[test]
    fn start_screen_draws_every_starting_point() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = DawApp::new();
        app.layout.show_start = true;
        let mut texts = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| app.draw_start_screen(ui.ctx(), 0.0));
            output.textures_delta.clear();
            texts = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        for title in [
            "Make a beat",
            "Sketch a song",
            "Record audio",
            "Empty project",
        ] {
            assert!(
                texts.iter().any(|t| t == title),
                "missing {title}: {texts:?}"
            );
        }
    }
}
