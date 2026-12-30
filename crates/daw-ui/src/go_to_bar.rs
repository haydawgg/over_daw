//! Navigate the arrangement without creating a marker or editing the loop.
use crate::{
    CommandId, DawApp, modal_focus::Modal, project_total_bars, theme, timeline, transport,
};
use daw_core::SignatureMap;
use eframe::egui;

#[derive(Default)]
pub(super) struct Prompt {
    text: String,
    focused: bool,
}

/// Bar and beat are one-based; the tick within a beat is zero-based.
/// Meter changes can truncate either the last bar or its last beat.
fn destination(input: &str, meter: &SignatureMap, last_bar: u32) -> Result<u64, String> {
    let mut parts = input.trim().split(['.', ':']);
    let number = |part: &str| {
        let part = part.trim();
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let Some(bar) = parts
        .next()
        .and_then(number)
        .filter(|b| (1..=u64::from(last_bar)).contains(b))
    else {
        return Err(format!("Choose a bar from 1 to {last_bar}"));
    };

    let start = meter.bar_tick(bar - 1);
    let end = meter.bar_tick(bar);
    let beat_len = meter.at(start).ticks_per_beat();
    let beats = (end - start).div_ceil(beat_len);
    let Some(beat) = number(parts.next().unwrap_or("1")).filter(|b| (1..=beats).contains(b)) else {
        return Err(format!("Bar {bar} has beats 1–{beats}"));
    };
    let beat_start = start + (beat - 1) * beat_len;
    let ticks = beat_len.min(end - beat_start);
    let Some(tick) = number(parts.next().unwrap_or("0")).filter(|t| *t < ticks) else {
        return Err(format!("Use ticks 0–{} for this beat", ticks - 1));
    };
    if parts.next().is_some() {
        return Err("Use bar, bar.beat or bar:beat:tick".into());
    }
    Ok(beat_start + tick)
}

impl DawApp {
    pub(super) fn draw_go_to_bar(&mut self, ctx: &egui::Context) {
        let enabled = self.command_enabled(CommandId::GoToBar, ctx);
        let Some(prompt) = &mut self.go_to_bar else {
            return;
        };
        let meter = self.project.signature_map();
        let last = timeline::canvas_bars(project_total_bars(&self.project));
        let mut jump = None;
        let modal = egui::Modal::new(egui::Id::unique("go_to_bar"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 56.).clamp(180., 336.));
                ui.spacing_mut().item_spacing.y = 7.;
                let title = ui.label(theme::heading("Go to Bar"));
                let field = ui
                    .add(
                        egui::TextEdit::singleline(&mut prompt.text)
                            .hint_text("Bar, bar.beat or bar:beat:tick")
                            .desired_width(f32::INFINITY)
                            .return_key(None),
                    )
                    .labelled_by(title.id);
                if !prompt.focused {
                    field.request_focus();
                    prompt.focused = true;
                }

                let tip = |text: String, color| {
                    egui::Label::new(egui::RichText::new(text).color(color)).truncate()
                };
                let target = if !enabled {
                    ui.add(tip(
                        "Wait for the take to finish".into(),
                        theme::role::ON_DANGER_CONTAINER,
                    ));
                    None
                } else if prompt.text.trim().is_empty() {
                    ui.add(tip(
                        format!(
                            "Bars 1–{last}  ·  Now {}",
                            meter.position(self.transport.playhead_tick)
                        ),
                        theme::palette::text_muted(),
                    ));
                    None
                } else {
                    match destination(&prompt.text, &meter, last) {
                        Ok(tick) => {
                            let local = meter.at(tick);
                            let time = transport::format_clock(tick, &self.project.tempo_map());
                            let preview = format!(
                                "{}  ·  {time}  ·  {}/{}",
                                meter.position(tick),
                                local.numerator,
                                local.denominator
                            );
                            ui.add(tip(preview, theme::role::display()));
                            Some(tick)
                        }
                        Err(reason) => {
                            ui.add(tip(reason, theme::role::ON_DANGER_CONTAINER));
                            None
                        }
                    }
                };
                ui.horizontal(|ui| {
                    if ui.add(theme::Button::new("Cancel")).clicked() {
                        ui.close();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let go =
                            ui.add_enabled(target.is_some(), theme::Button::primary("Go · Enter"));
                        if go.clicked()
                            || (field.has_focus() && crate::key_pressed_once(ui, egui::Key::Enter))
                        {
                            jump = target;
                        }
                        let region = self.project.transport.loop_region;
                        if region.enabled && target.is_some_and(|tick| tick >= region.end_tick) {
                            ui.add(tip("Playback wraps".into(), theme::role::accent()))
                                .on_hover_text("This position is past the loop. Turn off Loop to play from here.");
                        }
                    });
                });
            });
        let cancel = self.focus.modal_should_close(&modal, Modal::GoToBar);
        if cancel || jump.is_some() {
            self.go_to_bar = None;
            ctx.memory_mut(|m| m.stop_text_input());
        }
        if !cancel && let Some(tick) = jump {
            let tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
            self.transport
                .issue_seek_tick(tick, &mut self.project.transport, tx);
            // Don't shift an already visible edit. Otherwise leave some lead-in.
            let (left, right) = self.timeline.viewport_ticks.unwrap_or_default();
            if !(left..right).contains(&tick) {
                self.timeline
                    .scroll_to(tick.saturating_sub((right - left) / 3));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{SignaturePoint, TimeSignature};

    #[test]
    fn go_to_bar_understands_truncated_beats_and_meter_changes() {
        let meter = SignatureMap::new(
            TimeSignature::FOUR_FOUR,
            &[SignaturePoint {
                tick: 4100,
                signature: TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
            }],
        );
        for (text, expected) in [
            ("1", 0),
            ("1.4", 2880),
            ("02:1:259", 4099),
            ("3", 4100),
            (" 3.2 ", 4580),
            ("3:7:479", 7459),
        ] {
            assert_eq!(destination(text, &meter, 3), Ok(expected), "{text}");
        }
        for invalid in [
            "",
            "0",
            "4",
            "2.2",
            "2:1:260",
            "3:0",
            "3:8",
            "3:7:480",
            "3:",
            "3..1",
            "3:2:3:4",
            "-1",
            "18446744073709551615",
            "abc",
        ] {
            assert!(destination(invalid, &meter, 3).is_err(), "{invalid}");
        }
    }
}
