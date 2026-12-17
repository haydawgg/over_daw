//! One return at a time. The main faders and master controls aren't in
//! this view, so a cue adjustment can't accidentally change the house mix.
use super::{MixerOutput, MixerView, draw_vertical_stereo_meter, hardware_output_label};
use crate::theme::{self, Button, OnStyle, palette, role};
use daw_core::{Command, MidiLearnTarget, Project, Track, TrackSend};
use eframe::egui;

impl MixerView {
    pub(super) fn send_picker(&mut self, ui: &mut egui::Ui, project: &Project) {
        theme::Dropdown::new("mix_send_target", "Sends on Faders")
            .small()
            .tooltip("Choose a return to mix its sends without changing track volumes")
            .show(ui, |ui| {
                ui.set_max_width(280.0);
                let height = (ui.ctx().content_rect().height() - 80.).clamp(80., 360.);
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .show(ui, |ui| {
                        let returns = project.tracks.iter().filter(|t| t.is_return());
                        for (index, track) in returns.enumerate() {
                            // A return number disambiguates duplicate names; identity is always by ID.
                            let label = format!("{} · {}", index + 1, track.name);
                            if ui
                                .selectable_label(self.send_return == Some(track.id), label)
                                .clicked()
                            {
                                self.renaming = None;
                                self.send_return = Some(track.id);
                                ui.close();
                            }
                        }
                    });
            });
        if self.send_return.is_some()
            && ui
                .add(
                    Button::new("Main Mix")
                        .small()
                        .tooltip("Return to track volume faders"),
                )
                .clicked()
        {
            self.send_return = None;
        }
    }

    pub(super) fn send_bank(
        &mut self,
        ui: &mut egui::Ui,
        project: &mut Project,
        return_id: u64,
        selected: &mut Option<u64>,
        out: &mut MixerOutput,
        learn_badges: &[(MidiLearnTarget, String)],
    ) {
        let Some(bus) = project.track(return_id) else {
            return;
        };
        let destination = if let Some(pair) = bus.hardware_output {
            let mut label = hardware_output_label(pair);
            if usize::from(pair) >= self.available_output_pairs.max(1) {
                label.push_str(" (unavailable)");
            }
            label
        } else {
            bus.output_bus
                .and_then(|id| project.track(id))
                .map_or_else(|| "Master".to_owned(), |t| t.name.clone())
        };
        let number = 1 + project
            .tracks
            .iter()
            .filter(|t| t.is_return())
            .take_while(|t| t.id != return_id)
            .count();
        let caption = format!(
            "Sends to {} · {}  →  {}{}",
            number,
            bus.name,
            destination,
            if bus.muted { " · MUTED" } else { "" }
        );
        ui.add(
            egui::Label::new(theme::heading(&caption).color(if bus.muted {
                role::MUTE
            } else {
                role::MONITOR
            }))
            .truncate(),
        )
        .on_hover_text(caption);
        let throw = (ui.available_height() - 136.0).clamp(64.0, 560.0);
        let mut edits = Vec::new();
        ui.horizontal_top(|ui| {
            // Pin the destination meter while the sources scroll underneath the header.
            ui.vertical(|ui| {
                ui.set_width(62.0);
                ui.label(theme::micro_heading("Return"));
                draw_vertical_stereo_meter(
                    ui,
                    self.track_meters.entry(return_id).or_default(),
                    egui::vec2(26.0, throw + 34.0),
                );
            });
            egui::ScrollArea::both()
                .id_salt("send_faders_scroll")
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        for track in project.tracks.iter().filter(|t| !t.is_return()) {
                            if !project.send_targets(track.id).contains(&return_id) {
                                continue; // Would close a routing loop.
                            }
                            // Switching returns or reordering tracks must not carry over
                            // a focused value box, drag or keyboard nudge to another send.
                            let strip = ui.push_id((return_id, track.id), |ui| {
                                let accent = crate::track_accent_color(track);
                                egui::Frame::new()
                                    .fill(palette::BG2)
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        if *selected == Some(track.id) {
                                            accent
                                        } else {
                                            palette::STRIP_BORDER
                                        },
                                    ))
                                    .corner_radius(4.0)
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(96.0, throw + 100.0),
                                            egui::Layout::top_down(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        theme::heading(&track.name).color(accent),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(&track.name);
                                                if let Some(send) = self.send_controls(
                                                    ui,
                                                    track,
                                                    return_id,
                                                    throw,
                                                    out,
                                                    learn_badges,
                                                ) {
                                                    edits.push((track.id, send));
                                                }
                                            },
                                        );
                                    });
                            });
                            if ui.rect_contains_pointer(strip.response.rect)
                                && ui.input(|i| i.pointer.primary_pressed())
                            {
                                *selected = Some(track.id);
                            }
                        }
                    });
                });
        });
        for (id, send) in edits {
            if let Some(track) = project.track_mut(id) {
                apply_send(track, send, out);
            }
        }
    }

    fn send_controls(
        &self,
        ui: &mut egui::Ui,
        track: &Track,
        return_id: u64,
        throw: f32,
        out: &mut MixerOutput,
        learn_badges: &[(MidiLearnTarget, String)],
    ) -> Option<TrackSend> {
        let mut pre = track
            .sends
            .iter()
            .any(|s| s.return_id == return_id && s.pre_fader);
        let live = track
            .send_automation
            .iter()
            .find(|s| s.return_id == return_id && s.lane.is_active())
            .and_then(|s| s.lane.value_at(self.playhead_tick));
        let status = match live {
            Some(x) => format!("Auto {:.0}%", x * 100.0),
            None if track.muted => "Muted".into(),
            None if track.is_group() => "Group send".into(),
            None => "Send".into(),
        };
        ui.label(theme::micro_heading(status).color(if live.is_some() {
            role::AUTO_VOLUME
        } else {
            palette::TEXT_MUTED
        }));
        let original = track.send_level(return_id);
        let mut level = original;
        let slider = ui
            .add(
                theme::Slider::new(&mut level, 0.0..=1.0)
                    .vertical()
                    .width(throw)
                    .height(44.0)
                    .label(format!("{} send", track.name))
                    .fill(if pre { role::MONITOR } else { role::ACCENT })
                    .automation(live.map(|_| role::AUTO_VOLUME))
                    .live_value(live)
                    .tick(0.5)
                    .reset(0.0),
            )
            .on_hover_text(if live.is_some() {
                "Automation is active. This adjusts the fallback send. Right-click to show its lane."
            } else {
                "Drag to set the send. Double-click for silence. Right-click for automation or MIDI Learn."
            });
        let target = MidiLearnTarget::TrackSend {
            track_id: track.id,
            return_id,
        };
        if self.midi_learn_mode {
            crate::midi_learn::paint_learn_overlay(
                ui,
                slider.rect,
                self.midi_learn_target.as_ref() == Some(&target),
                learn_badges
                    .iter()
                    .find(|(t, _)| *t == target)
                    .map(|(_, b)| b.as_str()),
            );
            if slider.clicked() {
                out.learn_target = Some(target);
            }
            theme::readout(
                ui,
                &theme::format_unit(f64::from(original), theme::Unit::Percent),
                68.0,
            );
            return None;
        }
        // The themed slider follows any pointer button. Opening the menu
        // must not move a live send to the right-click position.
        let menu_press = ui.input(|i| i.pointer.secondary_down() || i.pointer.secondary_released());
        if menu_press {
            level = original;
        }
        slider.context_menu(|ui| {
            if ui.button("Automate Send (Show Lane)").clicked() {
                out.open_auto_lane =
                    Some((track.id, crate::timeline::AutoParam::Send { return_id }));
                ui.close();
            }
            if ui.button("MIDI Learn Send").clicked() {
                out.learn_target = Some(target);
                ui.close();
            }
        });
        let value = theme::value_box_sized(
            ui,
            egui::vec2(76.0, ui.spacing().interact_size.y),
            egui::DragValue::new(&mut level)
                .range(0.0..=1.0)
                .speed(0.002)
                .custom_formatter(|v, _| theme::format_unit(v, theme::Unit::Percent))
                .custom_parser(|t| {
                    theme::parse_unit(t, theme::Unit::Percent).filter(|v| v.is_finite())
                }),
        );
        let toggle = ui
            .add(
                Button::new(if pre { "Pre" } else { "Post" })
                    .small()
                    .min_width(68.0)
                    .toggled(pre, role::MONITOR, OnStyle::Tint)
                    .tooltip(if pre {
                        "Pre-fader: independent of track volume. Click for post-fader."
                    } else {
                        "Post-fader: follows track volume. Click for pre-fader."
                    }),
            )
            .clicked();
        if toggle {
            pre = !pre;
            out.discrete_edited = true;
        }

        // A fader jumps on mouse down, before egui reports a drag. Start undo
        // then, not one frame later, so the entire movement is one edit.
        if !menu_press {
            crate::track_slider_undo(&slider, &mut out.gesture_active, &mut out.discrete_edited);
        }
        crate::track_slider_undo(&value, &mut out.gesture_active, &mut out.discrete_edited);
        if ui.input(|i| i.pointer.primary_down())
            && (slider.is_pointer_button_down_on() || value.dragged())
        {
            out.auto_write = Some((
                track.id,
                crate::auto_write::AutoLaneKind::Send { return_id },
                level,
            ));
        }
        (toggle || original != level).then_some(TrackSend {
            return_id,
            level,
            pre_fader: pre,
        })
    }
}

fn apply_send(track: &mut Track, send: TrackSend, out: &mut MixerOutput) {
    // Ordinary post-fader sends disappear at zero. A zero Pre send is an
    // intentional, serializable tap choice: prepare a headphone mix before
    // bringing it up, and don't flip it back to Post when crossing silence.
    if send.pre_fader {
        if let Some(existing) = track
            .sends
            .iter_mut()
            .find(|s| s.return_id == send.return_id)
        {
            *existing = send;
        } else if track.sends.len() < daw_core::MAX_RETURNS {
            track.sends.push(send);
        }
    } else {
        track.set_send(send.return_id, send.level);
        if let Some(existing) = track
            .sends
            .iter_mut()
            .find(|s| s.return_id == send.return_id)
        {
            existing.pre_fader = false;
        }
    }
    let (kind, output_bus, hardware_output, sends) = track.routing();
    out.commands.push(Command::SetTrackRouting {
        track_id: track.id,
        kind,
        output_bus,
        hardware_output,
        sends: Box::new(sends),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Panel {
        ctx: egui::Context,
        mixer: MixerView,
        project: Project,
        selected: Option<u64>,
        undo: daw_core::UndoHistory,
        gesture: bool,
        labels: Vec<(String, egui::Rect)>,
        compact: bool,
    }

    impl Panel {
        fn new() -> Self {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            ctx.enable_accesskit();
            Self {
                ctx,
                mixer: MixerView::default(),
                project: crate::empty_project(),
                selected: None,
                undo: Default::default(),
                gesture: false,
                labels: vec![],
                compact: false,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> MixerOutput {
            let before = self.project.clone();
            let mut output = MixerOutput::default();
            let size = if self.compact {
                egui::vec2(480., 280.)
            } else {
                egui::vec2(1080., 640.)
            };
            let mut result = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |ui| {
                    output = self.mixer.ui(
                        ui,
                        &mut self.project,
                        &mut self.selected,
                        self.compact,
                        &[],
                        &[],
                        &[],
                    );
                },
            );
            result.textures_delta.clear();
            self.labels = result
                .platform_output
                .accesskit_update
                .unwrap()
                .nodes
                .into_iter()
                .filter_map(|(_, n)| {
                    let b = n.bounds()?;
                    Some((
                        n.label()?.to_owned(),
                        egui::Rect::from_min_max(
                            egui::pos2(b.x0 as f32, b.y0 as f32),
                            egui::pos2(b.x1 as f32, b.y1 as f32),
                        ),
                    ))
                })
                .collect();
            crate::history::commit_frame_undo(
                &mut self.undo,
                &mut self.gesture,
                &self.project,
                Some(&before),
                output.gesture_active,
                output.discrete_edited,
            );
            output
        }

        fn find(&self, label: &str) -> egui::Rect {
            self.labels
                .iter()
                .find(|(s, _)| s == label)
                .unwrap_or_else(|| panic!("missing {label}"))
                .1
        }

        fn press(&mut self, pos: egui::Pos2, pressed: bool) -> MixerOutput {
            self.frame(vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            }])
        }

        fn click(&mut self, label: &str) -> MixerOutput {
            self.frame(vec![]);
            let pos = self.find(label).center();
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.press(pos, true);
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.press(pos, false)
        }
    }

    #[test]
    fn pick_return_switch_and_exit_without_changing_mix() {
        let mut panel = Panel::new();
        panel.compact = true;
        panel.frame(vec![]);
        assert!(!panel.labels.iter().any(|(s, _)| s == "Sends on Faders"));
        let a = panel.project.add_return_track("Cue").unwrap();
        let b = panel.project.add_return_track("Cue").unwrap();
        // New tracks are numbered, but a rename can still repeat a name;
        // the picker must tell them apart by position.
        panel.project.track_mut(b).unwrap().name = "Cue".to_owned();
        let before = panel.project.clone();
        for (label, id) in [("1 · Cue", a), ("2 · Cue", b)] {
            panel.click("Sends on Faders");
            assert!(panel.click(label).commands.is_empty());
            panel.frame(vec![]);
            assert_eq!(panel.mixer.send_return, Some(id));
            assert!(panel.find("Track 1 send").height() >= 64.0);
            assert!(panel.find("Post").bottom() <= 280.);
        }
        panel.click("Main Mix");
        assert_eq!(panel.mixer.send_return, None);
        assert_eq!(panel.project, before);
        assert!(!panel.undo.can_undo());
    }

    #[test]
    fn compact_send_bank_fits_three_aligned_strips_beside_the_meter() {
        let mut panel = Panel::new();
        panel.compact = true;
        panel.project.add_track("Harmony").unwrap();
        panel.project.add_track("Bass").unwrap();
        panel.mixer.send_return = panel.project.add_return_track("Hall");
        panel.frame(vec![]);
        panel.frame(vec![]);
        let a = panel.find("Track 1 send");
        let b = panel.find("Harmony send");
        let c = panel.find("Bass send");
        assert_eq!(a.y_range(), b.y_range());
        assert_eq!(a.y_range(), c.y_range());
        assert!(a.right() < b.left() && b.right() < c.left() && c.right() <= 480.);
        assert_eq!(b.left() - a.left(), c.left() - b.left());
    }

    #[test]
    fn right_click_automates_the_correct_send_without_moving_it() {
        let mut panel = Panel::new();
        let src = panel.project.add_track("Bass").unwrap();
        panel.project.add_return_track("Hall").unwrap();
        let cue = panel.project.add_return_track("Phones").unwrap();
        panel.project.set_send_level(src, cue, 0.15);
        panel.mixer.send_return = Some(cue);
        let before = panel.project.clone();
        panel.frame(vec![]);
        let pos = panel.find("Bass send").center();
        panel.frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let out = panel.frame(vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Secondary,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert!(out.commands.is_empty() && out.auto_write.is_none());
        }
        let out = panel.click("Automate Send (Show Lane)");
        assert_eq!(
            out.open_auto_lane,
            Some((src, crate::timeline::AutoParam::Send { return_id: cue }))
        );
        assert_eq!(panel.project, before);
        assert!(!panel.undo.can_undo());
    }

    #[test]
    fn send_drag_is_one_undo_and_routes_only_the_chosen_send() {
        let mut panel = Panel::new();
        let src = panel.project.tracks[0].id;
        let cue = panel.project.add_return_track("Phones").unwrap();
        let reverb = panel.project.add_return_track("Hall").unwrap();
        panel.project.set_send_level(src, reverb, 0.25);
        panel.project.set_hardware_output(src, Some(2));
        panel.mixer.send_return = Some(cue);
        let mut lane = daw_core::AutomationLane {
            enabled: true,
            ..Default::default()
        };
        lane.insert_point(0, 0.8);
        panel.project.tracks[0]
            .send_automation
            .push(daw_core::SendLane {
                return_id: cue,
                lane,
            });
        panel.click("Post");
        let before = panel.project.clone();
        let pre = TrackSend {
            return_id: cue,
            level: 0.,
            pre_fader: true,
        };
        assert!(before.clone().sanitized().tracks[0].sends.contains(&pre));
        assert_eq!(panel.undo.undo_len(), 1);
        panel.frame(vec![]);
        let rect = panel.find("Track 1 send");
        let start = rect.center();
        panel.frame(vec![egui::Event::PointerMoved(start)]);
        let down = panel.press(start, true);
        assert!(down.gesture_active);
        assert_eq!(
            down.auto_write,
            Some((
                src,
                crate::auto_write::AutoLaneKind::Send { return_id: cue },
                0.5
            ))
        );
        let top = rect.center_top();
        let drag = panel.frame(vec![egui::Event::PointerMoved(top)]);
        let [
            Command::SetTrackRouting {
                track_id,
                hardware_output,
                sends,
                ..
            },
        ] = drag.commands.as_slice()
        else {
            panic!("expected only a routing command");
        };
        assert_eq!(*track_id, src);
        assert_eq!(*hardware_output, Some(2));
        assert!(sends.contains(&(reverb, 0.25, false)));
        assert!(sends.contains(&(cue, 1., true)));
        panel.press(top, false);
        panel.frame(vec![]);
        let mut expected = before.clone();
        expected.set_send_level(src, cue, 1.);
        assert_eq!(panel.project, expected);
        assert_eq!(panel.undo.undo_len(), 2);
        assert_eq!(panel.undo.undo(&panel.project).unwrap(), before);
    }

    #[test]
    fn feedback_and_return_strips_are_excluded_and_deleted_target_exits() {
        let mut panel = Panel::new();
        let cue = panel.project.add_return_track("Phones").unwrap();
        let group = panel.project.add_group_track("Submix").unwrap();
        panel.mixer.send_return = Some(cue);
        panel.frame(vec![]);
        panel.find("Submix send");
        assert!(panel.project.set_output_bus(cue, Some(group)));
        panel.frame(vec![]);
        panel.find("Track 1 send");
        assert!(
            !panel
                .labels
                .iter()
                .any(|(s, _)| s == "Phones send" || s == "Submix send")
        );
        assert!(panel.project.delete_track(cue));
        assert!(panel.frame(vec![]).commands.is_empty());
        assert_eq!(panel.mixer.send_return, None);
    }

    #[test]
    fn midi_learn_arms_the_send_without_touching_its_level() {
        let mut panel = Panel::new();
        let cue = panel.project.add_return_track("Phones").unwrap();
        panel.mixer.send_return = Some(cue);
        panel.mixer.midi_learn_mode = true;
        let before = panel.project.clone();
        let out = panel.click("Track 1 send");
        assert_eq!(
            out.learn_target,
            Some(MidiLearnTarget::TrackSend {
                track_id: before.tracks[0].id,
                return_id: cue
            })
        );
        assert_eq!(panel.project, before);
        assert!(!panel.undo.can_undo());
    }
}
