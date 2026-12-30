//! Factory patches are previewed off the audio and UI threads. Only the
//! latest selection may send audio to the shared preview channel.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PresetId {
    plugin: String,
    name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PresetSettings {
    favorites: Vec<PresetId>,
    recent: Vec<PresetId>,
    auto_preview: bool,
}

impl Default for PresetSettings {
    fn default() -> Self {
        Self {
            favorites: vec![],
            recent: vec![],
            auto_preview: true,
        }
    }
}

impl PresetSettings {
    fn note_load(&mut self, key: PresetId) {
        self.recent.retain(|id| id != &key);
        self.recent.insert(0, key);
        self.recent
            .truncate(crate::app_settings::MAX_RECENT_PLUGINS);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Favorites,
    Recent,
}

#[derive(Default)]
pub(super) struct Presets {
    pub show: bool,
    filter: Filter,
    selected: Option<PresetId>,
    // Bounded by the factory catalog. A new choice replaces queued work;
    // the one render already under way may finish populating the cache.
    cache: Vec<(PresetId, Arc<daw_core::DecodedAudio>)>,
    rendering: Option<(PresetId, mpsc::Receiver<Arc<daw_core::DecodedAudio>>)>,
    requested: Option<PluginDragPayload>,
    pub playing: bool,
}

impl PluginDragPayload {
    fn factory_id(&self) -> Option<PresetId> {
        (self.instrument
            && daw_engine::clap_host::is_builtin_bundle(&self.plugin.path)
            && matches!(
                self.plugin.id.as_str(),
                daw_plugins::DRUMS_ID | "org.overdaw.fm-keys"
            ))
        .then(|| PresetId {
            plugin: self.plugin.id.clone(),
            name: self.preset.map_or("Default", |p| p.0).into(),
        })
    }
}

impl Presets {
    pub fn active(&self) -> bool {
        self.playing || self.requested.is_some()
    }

    pub fn cancel(&mut self) {
        self.playing = false;
        self.requested = None;
    }

    fn poll(&mut self) -> Result<Option<Arc<daw_core::DecodedAudio>>, &'static str> {
        if let Some((key, rx)) = &self.rendering {
            match rx.try_recv() {
                Ok(audio) => {
                    self.cache.push((key.clone(), audio));
                    self.rendering = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rendering = None;
                    self.cancel();
                    return Err("Could not render preset preview");
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(payload) = &self.requested else {
            return Ok(None);
        };
        let key = payload.factory_id().ok_or("Preview unavailable")?;
        if let Some((_, audio)) = self.cache.iter().find(|(id, _)| id == &key) {
            self.requested = None;
            self.playing = true;
            return Ok(Some(audio.clone()));
        }
        if self.rendering.is_none() {
            let drums = key.plugin == daw_plugins::DRUMS_ID;
            let params = payload.preset.map(|p| p.1).unwrap_or_default();
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("preset-preview".into())
                .spawn(move || {
                    let audio = if drums {
                        patch_preview::<daw_plugins::Drums>(36, params)
                    } else {
                        patch_preview::<daw_plugins::FmKeys>(60, params)
                    };
                    let _ = tx.send(Arc::new(audio));
                })
                .map_err(|_| "Could not start preset preview")?;
            self.rendering = Some((key, rx));
        }
        Ok(None)
    }
}

impl SampleBrowser {
    pub(crate) fn with_preset_settings(mut self, settings: PresetSettings) -> Self {
        self.preset_settings = settings;
        self
    }

    pub(super) fn loaded_plugin(&mut self, payload: &PluginDragPayload) {
        self.note_recent_plugin(&payload.plugin.id);
        if payload.preset.is_some()
            && let Some(id) = payload.factory_id()
        {
            self.preset_settings.note_load(id);
        }
    }
    pub(crate) fn preview_active(&self) -> bool {
        self.preview_pending.is_some() || self.previewing.is_some() || self.presets.active()
    }
}

impl DawApp {
    pub(super) fn request_preset(&mut self, payload: PluginDragPayload) {
        self.stop_sample_preview();
        if !self.recording.timing_locked() {
            self.samples.presets.requested = Some(payload);
        }
    }

    pub(super) fn poll_preset(&mut self, ctx: &egui::Context, time: f64) {
        if self.samples.presets.requested.is_none() {
            return;
        }
        match self.samples.presets.poll() {
            Ok(Some(audio)) => self.send_command(Command::PreviewAudio(Some(audio))),
            Ok(None) => ctx.request_repaint_after(std::time::Duration::from_millis(10)),
            Err(reason) => {
                self.samples.presets.cancel();
                self.set_status(reason, true, time);
            }
        }
    }

    fn preset_rows(&self) -> Vec<(PresetId, PluginDragPayload)> {
        let browser = &self.samples;
        let settings = &browser.preset_settings;
        let needle = browser.filter.trim().to_lowercase();
        let mut rows = Vec::new();
        for plugin in &self.clap.discovered {
            if !plugin.is_instrument || !daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
                continue;
            }
            for preset in daw_plugins::host_api::builtin_presets_for(&plugin.id) {
                let payload = PluginDragPayload {
                    plugin: plugin.clone(),
                    instrument: true,
                    preset: Some((preset.name, preset.params)),
                };
                let Some(key) = payload.factory_id() else {
                    continue;
                };
                if !payload.label().to_lowercase().contains(&needle) {
                    continue;
                }
                let show = match browser.presets.filter {
                    Filter::All => true,
                    Filter::Favorites => settings.favorites.contains(&key),
                    Filter::Recent => settings.recent.contains(&key),
                };
                if show {
                    rows.push((key, payload));
                }
            }
        }
        if browser.presets.filter == Filter::Recent {
            rows.sort_by_key(|(key, _)| settings.recent.iter().position(|id| id == key));
        }
        rows
    }

    pub(super) fn draw_presets(&mut self, ui: &mut egui::Ui, time: f64) {
        theme::segmented(
            ui,
            "preset_filter",
            &mut self.samples.presets.filter,
            &[
                (Filter::All, "All"),
                (Filter::Favorites, "★ Favorites"),
                (Filter::Recent, "Recent"),
            ],
            theme::Size::Small,
        );
        let locked = self.recording.timing_locked();
        if ui
            .checkbox(
                &mut self.samples.preset_settings.auto_preview,
                "Auto preview",
            )
            .changed()
        {
            self.stop_sample_preview();
        }
        let rows = self.preset_rows();
        let mut selected = rows
            .iter()
            .position(|(id, _)| Some(id) == self.samples.presets.selected.as_ref());
        let mut audition = None;
        let mut reveal = false;
        if self.samples.has_focus
            && crate::modal_focus::shortcuts_allowed(ui.ctx())
            && !theme::slider_has_focus(ui.ctx())
        {
            let step = ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some(true)
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    Some(false)
                } else {
                    None
                }
            });
            if let Some(down) = step
                && !rows.is_empty()
            {
                let last = rows.len() - 1;
                let index = if down {
                    selected.map_or(0, |i| (i + 1).min(last))
                } else {
                    selected.map_or(last, |i| i.saturating_sub(1))
                };
                selected = Some(index);
                reveal = true;
                audition = selected.filter(|_| self.samples.preset_settings.auto_preview);
            }
        }
        if rows.is_empty() {
            ui.weak("No matching presets.");
        }
        let height = (ui.available_height() - 66.).max(48.);
        egui::ScrollArea::vertical()
            .id_salt("preset_rows")
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut previous = None;
                for (index, (key, payload)) in rows.iter().enumerate() {
                    if previous != Some(&key.plugin) {
                        ui.label(theme::micro_heading(&payload.plugin.name));
                        previous = Some(&key.plugin);
                    }
                    ui.horizontal(|ui| {
                        let favorites = &mut self.samples.preset_settings.favorites;
                        let favorite = favorites.contains(key);
                        if plugin_star(ui, favorite, &payload.label()) {
                            if favorite {
                                favorites.retain(|id| id != key);
                            } else {
                                favorites.push(key.clone());
                            }
                        }
                        let row = ui.add_sized(
                            [(ui.available_width() - 37.).max(40.), 23.],
                            egui::Button::new(&key.name)
                                .truncate()
                                .selected(selected == Some(index)),
                        );
                        if reveal && selected == Some(index) {
                            row.scroll_to_me(None);
                        }
                        if row.clicked() {
                            selected = Some(index);
                            audition =
                                selected.filter(|_| self.samples.preset_settings.auto_preview);
                        }
                        if ui
                            .add_enabled(
                                !locked,
                                theme::Button::icon(theme::Icon::Play)
                                    .small()
                                    .accessible_label(format!("Preview {}", payload.label())),
                            )
                            .clicked()
                        {
                            selected = Some(index);
                            audition = selected;
                        }
                    });
                }
            });
        let key = selected.map(|idx| rows[idx].0.clone());
        if let Some(index) = audition {
            self.request_preset(rows[index].1.clone());
        } else if self.samples.presets.selected != key {
            self.stop_sample_preview();
        }
        self.samples.presets.selected = key;
        if let Some(index) = selected {
            let payload = &rows[index].1;
            let replace = self
                .active_track_id()
                .and_then(|id| self.project.track(id))
                .is_some_and(|t| t.accepts_clips());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!locked && replace, theme::Button::new("Replace").small())
                    .on_hover_text("Replace the selected track’s instrument")
                    .clicked()
                {
                    self.load_browser_plugin(payload, time);
                }
                if ui
                    .add_enabled(
                        !locked,
                        theme::Button::new("Track")
                            .with_icon(theme::Icon::Plus)
                            .accessible_label("+ Track")
                            .small(),
                    )
                    .clicked()
                {
                    self.add_browser_plugin_track(payload, time);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_request_wins_and_cancel_discards_a_late_preview() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        let rows = app.preset_rows();
        assert!(rows.len() >= 8);
        let presets = &mut app.samples.presets;
        presets.requested = Some(rows[0].1.clone());
        assert!(presets.poll().unwrap().is_none());
        presets.requested = Some(rows[1].1.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let result = loop {
            if let Some(audio) = presets.poll().unwrap() {
                break audio;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let expected = &presets
            .cache
            .iter()
            .find(|(id, _)| *id == rows[1].0)
            .unwrap()
            .1;
        assert!(Arc::ptr_eq(&result, expected));
        app.request_preset(rows[2].1.clone());
        assert!(app.samples.presets.poll().unwrap().is_none());
        app.set_sample_browser_open(false);
        assert!(!app.samples.preview_active());
        assert!(app.samples.presets.poll().unwrap().is_none());
        assert_eq!(before, app.project);
    }

    #[test]
    fn preset_search_favorites_and_load_use_the_actual_patch() {
        let mut app = DawApp::new();
        app.samples.filter = "warm tine".into();
        let rows = app.preset_rows();
        assert_eq!(rows.len(), 1);
        let (key, payload) = &rows[0];
        app.samples.presets.filter = Filter::Favorites;
        assert!(app.preset_rows().is_empty());
        app.samples.preset_settings.favorites.push(key.clone());
        assert_eq!(app.preset_rows(), rows);
        let tid = app.project.tracks[0].id;
        app.selected_track_id = Some(tid);
        let before = app.project.track(tid).unwrap().clap_instrument.clone();
        assert!(app.load_browser_plugin(payload, 0.));
        app.samples.presets.filter = Filter::Recent;
        assert_eq!(app.preset_rows(), rows);
        let loaded = app
            .project
            .track(tid)
            .unwrap()
            .clap_instrument
            .as_ref()
            .unwrap();
        assert_eq!(loaded.state_blob, payload.config().state_blob);
        assert!(app.perform_undo(1.));
        assert_eq!(app.project.track(tid).unwrap().clap_instrument, before);
    }
}
