//! Musical divisions, echo spacing and the live wet attenuation on a Delay card.

use super::*;
use daw_plugins::host_api::delay::{self, DIVISIONS};
use theme::palette;

impl DawApp {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn delay_face(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        instance_id: u64,
        params: &[ClapParamInfo],
        edited: &mut Vec<(ClapPluginRole, u32, f64)>,
        held: &mut bool,
        role_slot: ClapPluginRole,
    ) {
        let slot = match role_slot {
            ClapPluginRole::Instrument => 0,
            ClapPluginRole::Effect(i) => i + 1,
        };
        let tick = self.transport.playhead_tick;
        let bpm = self.project.tempo_map().bpm_at_tick(tick);
        let parameter = |id| params.iter().find(|p| p.id == id);
        let live =
            |id| crate::midi_learn::param_live_value(&self.project, track_id, slot, id, tick);
        let value = |id| {
            live(id)
                .map(f64::from)
                .or_else(|| parameter(id).map(|p| p.value))
                .unwrap_or_default()
        };
        let division = (value(delay::SYNC).round() as usize).min(DIVISIONS.len() - 1);
        let seconds = delay::seconds(division, bpm);
        let millis = seconds.map_or_else(|| value(delay::TIME), |s| s * 1000.);
        let feedback = value(delay::FEEDBACK) as f32;
        let compact = ui.clip_rect().height() < 280.;
        let reduction = self.chain_meter(instance_id);
        if compact {
            ui.spacing_mut().item_spacing.y = 1.;
            ui.spacing_mut().interact_size.y = 16.;
        }
        let learning = self.midi_learn.mode;
        let picker = ui.scope(|ui| {
            if learning {
                ui.disable();
            }
            grid_picker(
                ui,
                instance_id,
                division,
                millis,
                bpm,
                compact.then_some(reduction),
            )
        });
        let choice = picker.inner;
        if learning {
            self.learn_over(ui, picker.response.rect, track_id, role_slot, delay::SYNC);
        } else if choice != division
            && let Some(param) = parameter(delay::SYNC)
        {
            self.auto_write
                .queue_param(track_id, role_slot, param, choice as f64);
            edited.push((role_slot, delay::SYNC, choice as f64));
        }
        echo_map(
            ui,
            millis * bpm / 60000.,
            feedback,
            (!compact).then_some(reduction),
        );
        ui.spacing_mut().item_spacing.y = if compact { 1. } else { 3. };
        ui.spacing_mut().item_spacing.x = 18.;
        for pair in [
            [delay::TIME, delay::FEEDBACK],
            [delay::PING_PONG, delay::TONE],
            [delay::DUCK, delay::MIX],
        ] {
            ui.columns(2, |columns| {
                for (ui, id) in columns.iter_mut().zip(pair) {
                    let Some(param) = parameter(id) else {
                        continue;
                    };
                    let live = crate::midi_learn::param_live_value(
                        &self.project,
                        track_id,
                        slot,
                        id,
                        tick,
                    );
                    let locked = id == delay::TIME && seconds.is_some();
                    let mut value = if locked {
                        millis as f32
                    } else {
                        param.value as f32
                    };
                    let response = delay_slider(ui, param, &mut value, live, locked, compact);
                    if !locked {
                        self.finish_chain_slider(
                            ui, track_id, role_slot, param, response, value, edited, held,
                        );
                    }
                }
            });
        }
    }
}

fn grid_picker(
    ui: &mut egui::Ui,
    instance: u64,
    division: usize,
    millis: f64,
    bpm: f64,
    compact_reduction: Option<f32>,
) -> usize {
    let mut choice = division;
    ui.horizontal(|ui| {
        theme::caption(ui, "Sync");
        theme::Dropdown::new(("delay-grid", instance), DIVISIONS[division].0)
            .small()
            .width(84.)
            .accessible_label("Delay sync")
            .tooltip("T = triplet, D = dotted. Free restores your Time setting.")
            .show(ui, |ui| {
                for (index, &(label, _)) in DIVISIONS.iter().enumerate() {
                    let name = match label.chars().last() {
                        Some('D') => format!("{} dotted", label.trim_end_matches('D')),
                        Some('T') => format!("{} triplet", label.trim_end_matches('T')),
                        _ => label.to_owned(),
                    };
                    if ui.selectable_label(index == division, name).clicked() {
                        choice = index;
                        ui.close();
                    }
                }
            });
        ui.label(
            egui::RichText::new(format!("{millis:.1} ms"))
                .color(role::accent())
                .strong(),
        );
        theme::caption(ui, &format!("at {bpm:.1} BPM"));
        if let Some(db) = compact_reduction {
            ui.label(
                egui::RichText::new(duck_label(db))
                    .size(12.0)
                    .color(palette::text()),
            );
        }
    });
    choice
}

fn delay_slider(
    ui: &mut egui::Ui,
    param: &ClapParamInfo,
    value: &mut f32,
    live: Option<f32>,
    locked: bool,
    compact: bool,
) -> egui::Response {
    let live = live.filter(|_| !locked);
    let shown = live.unwrap_or(*value);
    let label = match param.id {
        delay::TIME => format!("{shown:.1} ms"),
        delay::TONE => theme::format_unit(f64::from(shown), theme::Unit::Hertz),
        _ => format!("{:.0} %", shown * 100.),
    };
    ui.horizontal(|ui| {
        theme::caption(
            ui,
            if locked {
                "Time · synced"
            } else {
                &param.name
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let color = if live.is_some() {
                role::AUTO_PARAM
            } else {
                palette::text()
            };
            ui.label(egui::RichText::new(label).size(12.0).color(color));
        });
    });
    let range = param.min_value as f32..=param.max_value as f32;
    let slider = theme::Slider::new(value, range)
        .height(if compact { 15. } else { 20. })
        .width(ui.available_width())
        .label(param.name.clone())
        .reset(param.default_value as f32)
        .logarithmic(param.id == delay::TONE)
        .automation(live.map(|_| role::AUTO_PARAM))
        .live_value(live);
    let response = ui.add_enabled(!locked, slider);
    match param.id {
        delay::DUCK => {
            response.on_hover_text("Lower echoes while you play. They return between phrases.")
        }
        delay::TIME => response.on_disabled_hover_text("Choose Free to edit time in milliseconds."),
        _ => response,
    }
}

fn duck_label(db: f32) -> String {
    if db < 0.05 {
        "Duck 0.0 dB".to_owned()
    } else {
        format!("Duck {db:.1} dB")
    }
}

fn echo_map(ui: &mut egui::Ui, spacing: f64, feedback: f32, reduction: Option<f32>) {
    let compact = reduction.is_none();
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), if compact { 16. } else { 43. }),
        egui::Sense::hover(),
    );
    response.on_hover_text("Four quarter notes. The white line is the dry hit, blue bars show repeat timing and feedback. Duck reads live wet reduction.");
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4., palette::well());
    let chart = rect.shrink2(egui::vec2(10., if compact { 2. } else { 7. }));
    let width = chart.width() - if compact { 0. } else { 92. };
    for i in 0..=4 {
        let x = chart.left() + width * i as f32 / 4.;
        p.vline(
            x,
            chart.y_range(),
            (
                if i == 0 { 2. } else { 1. },
                if i == 0 {
                    palette::text()
                } else {
                    palette::line()
                },
            ),
        );
    }
    let mut level = 1.;
    for i in 1..=32 {
        let x = chart.left() + width * i as f32 * spacing as f32 / 4.;
        if x > chart.left() + width || level < 0.02 {
            break;
        }
        p.vline(
            x,
            chart.bottom() - chart.height() * level..=chart.bottom(),
            (3., role::accent()),
        );
        level *= feedback;
    }
    let Some(reduction) = reduction else {
        return;
    };
    let meter = egui::Rect::from_min_size(
        egui::pos2(chart.right() - 78., chart.bottom() - 6.),
        egui::vec2(78., 5.),
    );
    p.rect_filled(meter, 2., palette::line());
    p.rect_filled(
        egui::Rect::from_min_size(
            meter.min,
            egui::vec2(meter.width() * (reduction / 24.).clamp(0., 1.), 5.),
        ),
        2.,
        role::accent(),
    );
    p.text(
        chart.right_top(),
        egui::Align2::RIGHT_TOP,
        duck_label(reduction),
        egui::FontId::proportional(12.0),
        palette::text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_preset_on_return_is_fully_wet_one_undo_and_survives_reopen() {
        let mut app = DawApp::new();
        app.project = daw_core::Project::demo_4bar();
        app.add_return(true, 0.);
        let ret = app.selected_track_id.unwrap();
        let send = app.project.tracks[0].id;
        assert!(app.project.set_send_level(send, ret, 0.75));
        let preset = daw_plugins::host_api::builtin_presets_for(daw_plugins::DELAY_ID)
            .into_iter()
            .find(|p| p.name == "Ducked Lead")
            .unwrap();
        let before = app.project.clone();
        let undo = app.edits.undo_len();
        app.apply_chain_request(
            ret,
            ChainRequest::BuiltinPreset {
                role: ClapPluginRole::Effect(0),
                params: preset.params,
            },
            0.,
        );
        assert_eq!(app.edits.undo_len(), undo + 1);
        let mut params = preset.params.to_vec();
        params.insert(0, (delay::MIX, 1.));
        let state = daw_plugins::preset_state(daw_plugins::DELAY_ID, &params).unwrap();
        assert_ne!(
            state,
            daw_plugins::preset_state(daw_plugins::DELAY_ID, preset.params).unwrap()
        );
        let path = tempfile::tempdir().unwrap();
        let file = path.path().join("Lead.overdaw.json");
        app.project.save_to_file(&file).unwrap();
        let reload = daw_core::Project::load_from_file(&file).unwrap();
        assert_eq!(
            &*reload.track(ret).unwrap().clap_effects[0].state_blob,
            state
        );
        let undone = app.edits.undo_project(&app.project).unwrap();
        assert_eq!(undone, before);
        let redone = app.edits.redo_project(&undone).unwrap();
        assert_eq!(redone, app.project);
    }
}
