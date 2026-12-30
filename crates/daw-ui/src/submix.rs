//! Mixer selection and preview for inserting one shared gain stage.

use std::collections::BTreeSet;

use daw_core::{Project, SubmixError, SubmixOutput};
use eframe::egui;

use crate::{
    BottomTab, DawApp, edit::Sync, mixer::hardware_output_label, modal_focus::Modal, theme,
};

pub(super) struct Prompt {
    name: String,
    filter: String,
    selected: BTreeSet<u64>,
    focus_name: bool,
}

impl Prompt {
    fn new(project: &Project, selected_track: Option<u64>) -> Self {
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    "Submix".into()
                } else {
                    format!("Submix {n}")
                }
            })
            .find(|name| project.tracks.iter().all(|track| track.name != *name))
            .expect("finite track count");
        Self {
            name,
            filter: String::new(),
            selected: selected_track
                .filter(|id| project.track(*id).is_some())
                .into_iter()
                .collect(),
            focus_name: true,
        }
    }
}

fn output_label(project: &Project, output: SubmixOutput) -> String {
    match output {
        SubmixOutput::Master => "Master".into(),
        SubmixOutput::Bus(id) => project
            .track(id)
            .map(|track| track.name.clone())
            .unwrap_or_else(|| "Missing bus".into()),
        SubmixOutput::Hardware(pair) => hardware_output_label(pair),
    }
}

fn error_text(error: SubmixError) -> &'static str {
    match error {
        SubmixError::PickChannels => "Choose at least two different channels.",
        SubmixError::MissingChannel => "A selected channel no longer exists.",
        SubmixError::DifferentOutputs => {
            "Choose channels with the same output. No routes have changed."
        }
        SubmixError::InvalidOutput => "The shared output is no longer a valid route.",
        SubmixError::TrackLimit => "The project is at its track limit.",
        SubmixError::GroupLimit => "The project is at its group bus limit.",
        SubmixError::EmptyName => "Give the new bus a name.",
    }
}

impl DawApp {
    pub(super) fn open_submix(&mut self) {
        self.submix_prompt = Some(Prompt::new(&self.project, self.selected_track_id));
    }

    fn submix_transport_block(&self) -> Option<&'static str> {
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            Some("Finish the recording before creating a submix.")
        } else if self.project.transport.playing
            || self.transport.playing_target(&self.project.transport)
        {
            Some("Close this dialog and stop playback before creating a submix.")
        } else if self.edits.dragging() {
            Some("Finish the current edit before creating a submix.")
        } else {
            None
        }
    }

    fn commit_submix(&mut self, name: &str, sources: &[u64], time: f64) -> bool {
        if let Some(reason) = self.submix_transport_block() {
            self.set_status(reason, true, time);
            return false;
        }
        if let Err(error) = self.project.submix_output(sources) {
            self.set_status(error_text(error), true, time);
            return false;
        }
        let result = self.edit(Sync::TRACKS, |app| {
            let result = app.project.add_submix(name, sources);
            if let Ok(group) = result {
                app.selected_track_id = Some(group);
                app.selected_clip = None;
                app.timeline.selection.clear();
            }
            result
        });
        match result {
            Ok(group) if !self.edits.last_edit_rejected() => {
                self.bottom_tab = BottomTab::Mixer;
                self.focus.editor = crate::modal_focus::EditorFocus::Mixer;
                self.mixer.reveal_track(group);
                self.set_status(
                    format!("Created “{}” from {} channels", name.trim(), sources.len()),
                    false,
                    time,
                );
                true
            }
            Err(error) => {
                self.set_status(error_text(error), true, time);
                false
            }
            Ok(_) => false,
        }
    }

    pub(super) fn draw_submix(&mut self, ctx: &egui::Context, time: f64) {
        let blocked = self.submix_transport_block();
        let Some(prompt) = &mut self.submix_prompt else {
            return;
        };
        let project = &self.project;
        let mut create = None;
        let modal = egui::Modal::new(egui::Id::unique("create_submix"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                let height = ctx.content_rect().height();
                let compact = height < 415.;
                ui.set_width((ctx.content_rect().width() - 52.).clamp(164., 462.));
                ui.spacing_mut().item_spacing.y = if compact { 4. } else { 7. };
                ui.label(theme::heading("Create Submix"));
                if !compact {
                    ui.label("Mix several channels with one fader. Their sends and downstream output stay in place.");
                }

                let name_label = ui.label(theme::micro_heading("Bus name"));
                let name = ui.add(
                    egui::TextEdit::singleline(&mut prompt.name)
                        .char_limit(64)
                        .desired_width(f32::INFINITY),
                ).labelled_by(name_label.id);
                if std::mem::take(&mut prompt.focus_name) {
                    name.request_focus();
                }

                ui.horizontal(|ui| {
                    let label = ui.label(theme::micro_heading("Filter"));
                    ui.add(
                        egui::TextEdit::singleline(&mut prompt.filter)
                            .hint_text("Find channels or outputs")
                            .char_limit(64)
                            .desired_width(f32::INFINITY),
                    ).labelled_by(label.id);
                });
                let filter = prompt.filter.trim().to_lowercase();
                let list_h = (height - if compact { 216. } else { 268. }).clamp(48., 166.);
                egui::Frame::new()
                    .fill(theme::palette::sunken())
                    .inner_margin(6.)
                    .corner_radius(crate::theme::radius::SM)
                    .show(ui, |ui| {
                        // Reserve the scrollbar gutter and give *all* rows
                        // the same width, independent of channel name length.
                        let row_width = ui.available_width() - 14.;
                        let output_width = (row_width * 0.37).min(145.);
                        let channel_width = (row_width - output_width - ui.spacing().item_spacing.x).max(62.);
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(channel_width, 20.),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_width(channel_width);
                                    ui.label(theme::micro_heading("Channels"));
                                },
                            );
                            ui.label(theme::micro_heading("Output"));
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("submix_channels")
                            .auto_shrink([false, false])
                            .min_scrolled_height(list_h)
                            .max_height(list_h)
                            .show(ui, |ui| {
                                let mut any = false;
                                for track in &project.tracks {
                                    let output = output_label(project, SubmixOutput::of(track));
                                    if !filter.is_empty()
                                        && !track.name.to_lowercase().contains(&filter)
                                        && !output.to_lowercase().contains(&filter)
                                    {
                                        continue;
                                    }
                                    any = true;
                                    ui.push_id(track.id, |ui| {
                                        let mut chosen = prompt.selected.contains(&track.id);
                                        ui.horizontal(|ui| {
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(channel_width, 21.),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.set_width(channel_width);
                                                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                                                    if ui.add(egui::Checkbox::new(&mut chosen, &track.name))
                                                        .on_hover_text(&track.name).changed()
                                                    {
                                                        if chosen {
                                                            prompt.selected.insert(track.id);
                                                        } else {
                                                            prompt.selected.remove(&track.id);
                                                        }
                                                    }
                                                },
                                            );
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(output_width, 21.),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.set_width(output_width);
                                                    ui.add(egui::Label::new(
                                                        egui::RichText::new(&output).color(theme::palette::text_muted()),
                                                    ).truncate()).on_hover_text(&output);
                                                },
                                            );
                                        });
                                    });
                                }
                                if !any {
                                    ui.label("No matching channels.");
                                }
                            });
                    });

                let sources: Vec<_> = prompt.selected.iter().copied().collect();
                let destination = project.submix_output(&sources);
                let name = prompt.name.trim();
                let reason = blocked
                    .or_else(|| destination.as_ref().err().copied().map(error_text))
                    .or(name.is_empty().then_some(error_text(SubmixError::EmptyName)));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{} selected", sources.len())).strong());
                    if let Ok(output) = destination {
                        let label = format!("Output stays: {}", output_label(project, output));
                        ui.add(egui::Label::new(&label).truncate()).on_hover_text(label);
                    }
                });
                let pending_selection = blocked.is_none() && destination == Err(SubmixError::PickChannels);
                let hint = reason.unwrap_or(match destination {
                    Ok(SubmixOutput::Hardware(_)) => "This direct output still bypasses Master.",
                    _ => "Starts at 0 dB. One Undo restores the previous routes.",
                });
                ui.label(
                    egui::RichText::new(hint).color(if reason.is_some() && !pending_selection {
                        theme::role::ON_DANGER_CONTAINER
                    } else {
                        theme::palette::text_muted()
                    }),
                );
                ui.horizontal(|ui| {
                    if ui.add(theme::Button::new("Cancel")).clicked() {
                        ui.close();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(reason.is_none(), theme::Button::primary("Create Submix")).clicked() {
                            create = Some((name.to_owned(), sources));
                        }
                    });
                });
            });
        let cancel = self.focus.modal_should_close(&modal, Modal::Submix);
        if cancel || create.is_some() {
            self.submix_prompt = None;
            ctx.memory_mut(|m| m.stop_text_input());
        }
        if !cancel && let Some((name, sources)) = create {
            self.commit_submix(&name, &sources, time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submix_does_not_edit_routes_while_playback_is_active() {
        let mut app = DawApp::new();
        let sources: Vec<_> = (0..2)
            .map(|i| app.project.add_track(format!("Source {i}")).unwrap())
            .collect();
        app.project.transport.playing = true;
        let before = app.project.clone();
        assert!(!app.commit_submix("Busy", &sources, 0.));
        assert_eq!(app.project, before);
        assert!(!app.edits.can_undo());
    }
}
