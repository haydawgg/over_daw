//! Saved layouts, saved grooves and the session's take log. These tools used
//! to share a floating Studio window; each now lives where it is used:
//! layouts under View › Layouts, grooves in the piano roll's groove
//! controls, the take report and plug-in CPU in Session Reliability, and
//! A/B mix snapshots in the Mixer header. The library keeps its `studio`
//! key in the settings file, so existing saved layouts and grooves load.

use crate::{BottomTab, DawApp, SelectedClip};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Layouts and grooves saved on this computer (persisted in app settings).
#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Library {
    #[serde(default)]
    pub(crate) grooves: BTreeMap<String, Vec<i64>>,
    #[serde(default)]
    pub(crate) layouts: BTreeMap<String, Workspace>,
}

/// A saved arrangement of panels, editor tab and zoom.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Workspace {
    tab: u8,
    height: Option<f32>,
    inspector: bool,
    mixer_inspector: bool,
    samples: bool,
    keyboard: bool,
    overview: bool,
    zoom: f32,
}

/// Session state behind the rehomed Studio tools.
#[derive(Default)]
pub(crate) struct Studio {
    /// Saved layouts. Saved grooves live in the piano roll while the app
    /// runs and are folded back in when settings are saved.
    pub library: Library,
    /// Name typed for the next saved layout.
    pub(crate) layout_name: String,
    pub last_takes: Vec<String>,
    pub(crate) take_preview: Option<crate::reliability::take_compare::Preview>,
    /// Open Session Reliability on its Takes page at the next frame.
    pub(crate) takes_requested: bool,
    /// Result of the last take or plug-in action, shown in Session Reliability.
    pub(crate) notice: String,
    pub(crate) measured: BTreeMap<u64, (daw_engine::clap_host::ProcessingStats, f64)>,
}

impl Studio {
    pub fn new(library: Library) -> Self {
        Self {
            library,
            ..Self::default()
        }
    }

    /// Shows the take report in Session Reliability.
    pub(crate) fn show_takes(&mut self) {
        self.takes_requested = true;
        self.notice.clear();
    }

    pub fn recorded(&mut self, name: String, secs: f64, dropped: u64, errors: u64) {
        self.last_takes.push(format!(
            "{name}   {secs:.2} s   ·   {dropped} lost frames   ·   {errors} stream errors"
        ));
        if dropped > 0 || errors > 0 {
            self.show_takes();
        }
    }
}

impl DawApp {
    /// The library as it is saved: layouts plus the piano roll's grooves.
    pub(crate) fn saved_library(&self) -> Library {
        Library {
            grooves: self.piano_roll.saved_grooves.clone(),
            layouts: self.studio.library.layouts.clone(),
        }
    }

    /// View › Layouts: save the current layout under a name, recall or
    /// remove saved ones.
    pub(crate) fn saved_layouts_menu(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.studio.layout_name)
                    .char_limit(48)
                    .desired_width(130.)
                    .hint_text("Layout name"),
            );
            let name = self.studio.layout_name.trim().to_owned();
            if ui
                .add_enabled(!name.is_empty(), egui::Button::new("Save"))
                .on_hover_text("Save the panels, editor tab and zoom on this computer")
                .clicked()
            {
                let layout = self.current_workspace();
                self.studio.library.layouts.insert(name, layout);
                self.studio.layout_name.clear();
            }
        });
        let mut recall = None;
        let mut remove = None;
        for name in self.studio.library.layouts.keys() {
            ui.horizontal(|ui| {
                if ui.button(name).clicked() {
                    recall = Some(name.clone());
                }
                if ui
                    .add(crate::theme::Button::new("Remove").small())
                    .on_hover_text(format!("Delete the saved layout “{name}”"))
                    .clicked()
                {
                    remove = Some(name.clone());
                }
            });
        }
        if let Some(name) = remove {
            self.studio.library.layouts.remove(&name);
        }
        if let Some(layout) =
            recall.and_then(|name| self.studio.library.layouts.get(&name).cloned())
        {
            self.apply_workspace(&layout);
            ui.close();
        }
    }

    /// View › Folders: fold or unfold arrangement folders (set a track's
    /// folder from its arrangement menu). Folding only changes the view.
    pub(crate) fn folders_menu(&mut self, ui: &mut egui::Ui) {
        let mut paths = std::collections::BTreeSet::new();
        for t in &self.project.tracks {
            let mut path = t.folder.as_str();
            while !path.is_empty() {
                paths.insert(path.to_owned());
                path = path.rsplit_once('/').map_or("", |v| v.0);
            }
        }
        ui.add_enabled_ui(!paths.is_empty(), |ui| {
            ui.menu_button("Folders", |ui| {
                ui.set_min_width(200.0);
                for path in paths {
                    let folded = &mut self.timeline.folded_folders;
                    let mut open = !folded.contains(&path);
                    if crate::theme::checkbox(ui, &mut open, &path).changed() {
                        if open {
                            folded.remove(&path);
                        } else {
                            folded.insert(path);
                        }
                    }
                }
                ui.separator();
                if ui
                    .add_enabled(
                        !self.timeline.folded_folders.is_empty(),
                        egui::Button::new("Expand All Folders"),
                    )
                    .clicked()
                {
                    self.timeline.folded_folders.clear();
                    ui.close();
                }
            })
        })
        .response
        .on_disabled_hover_text("Put tracks in folders from their arrangement menu");
    }

    fn current_workspace(&self) -> Workspace {
        Workspace {
            tab: match self.bottom_tab {
                BottomTab::PianoRoll => 0,
                BottomTab::Devices => 1,
                BottomTab::Mixer => 2,
            },
            height: self.layout.arrange_height,
            inspector: self.layout.show_synth_panel,
            mixer_inspector: self.layout.show_mixer_inspector,
            samples: self.samples.open,
            keyboard: self.layout.show_keyboard_panel,
            overview: self.transport.show_overview,
            zoom: self.timeline.pixels_per_beat,
        }
    }

    pub(crate) fn apply_workspace(&mut self, l: &Workspace) {
        self.layout.arrange_height = l.height;
        self.layout.show_synth_panel = l.inspector;
        self.layout.show_mixer_inspector = l.mixer_inspector;
        self.layout.show_keyboard_panel = l.keyboard;
        self.bottom_tab = match l.tab {
            1 => BottomTab::Devices,
            2 => BottomTab::Mixer,
            _ => BottomTab::PianoRoll,
        };
        // The menu bar paints before the editor's tab-change handler, but
        // set the focus here too so the recalled editor takes keys at once.
        self.focus.editor = match self.bottom_tab {
            BottomTab::Mixer => crate::EditorFocus::Mixer,
            BottomTab::PianoRoll if matches!(self.selected_clip, Some(SelectedClip::Midi(_))) => {
                crate::EditorFocus::PianoRoll
            }
            _ => crate::EditorFocus::Timeline,
        };
        // End a note drag so its preview note cannot hang.
        if let Some((tid, pitch)) = self.piano_roll.cancel_active_drag() {
            self.send_command(daw_core::Command::NoteOff {
                track_id: tid,
                pitch,
            });
        }
        self.set_sample_browser_open(l.samples);
        self.transport.show_overview = l.overview;
        self.timeline.pixels_per_beat = l.zoom.clamp(0.01, 160.);
    }
}
