//! User bindings are sparse overrides. Missing entries follow registry defaults,
//! including future additions. An explicit empty binding disables every alternate.
use crate::theme::PickerExt as _;
use crate::{CommandId as Id, DawApp, theme};
use egui::{Context, Event, Key, KeyboardShortcut as Shortcut, Modifiers};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

enum Change {
    Assign(String),
    Clear,
    Reset,
}

type Bindings = BTreeMap<String, Option<String>>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    current: Bindings,
    presets: BTreeMap<String, Bindings>,
    active: String,
}

#[derive(Default)]
pub(crate) struct Editor {
    pub customize: bool,
    recording: Option<Id>,
    query: String,
    changed_only: bool,
    name: Option<String>,
    message: Option<String>,
    confirm_reset: bool,
    map: Arc<Keymap>,
    pub preferences: Preferences,
}

#[derive(Default)]
pub(crate) struct Keymap(HashMap<Id, Option<Shortcut>>);

fn slot() -> egui::Id {
    egui::Id::NULL.with("OverDAW shortcuts")
}

impl Keymap {
    pub fn get(ctx: &Context) -> Arc<Self> {
        ctx.data(|data| data.get_temp(slot())).unwrap_or_default()
    }

    pub fn keys(&self, id: Id) -> &[Shortcut] {
        self.0.get(&id).map_or(id.spec().keys, Option::as_slice)
    }

    pub fn reference_label(&self, id: Id) -> &'static str {
        // No two default commands share a key, so every row reads as its label.
        id.spec().label
    }

    pub fn matches(&self, id: Id, key: Key, modifiers: Modifiers) -> bool {
        self.keys(id)
            .iter()
            .any(|b| key == b.logical_key && modifiers.matches_exact(b.modifiers))
    }

    pub fn consume(&self, id: Id, input: &mut egui::InputState) -> bool {
        // egui's consume_shortcut accepts extra Shift/Alt. User bindings may
        // differ by just one of those modifiers, so match the full chord.
        let mut found = false;
        input.events.retain(|e| {
            if let Event::Key {
                key,
                modifiers,
                pressed: true,
                repeat,
                ..
            } = e
                && self.matches(id, *key, *modifiers)
            {
                found |= !repeat;
                false
            } else {
                true
            }
        });
        found
    }

    fn parse(bindings: &Bindings) -> Result<Self, String> {
        let mut map = Self::default();
        for &id in Id::ALL {
            if fixed(id) {
                continue;
            }
            if let Some(value) = bindings.get(id.code()) {
                let key = value.as_deref().map(decode).transpose()?;
                map.0.insert(id, key);
            }
        }
        let mut seen = HashMap::new();
        for &id in Id::ALL {
            for &key in map.keys(id) {
                if let Some(other) = seen.insert(key, id) {
                    return Err(format!(
                        "{} and {} share the same shortcut.",
                        other.spec().label,
                        id.spec().label
                    ));
                }
            }
        }
        Ok(map)
    }
}

fn fixed(id: Id) -> bool {
    matches!(
        id,
        Id::ReleaseNotes
            | Id::Copy
            | Id::Cut
            | Id::Paste
            | Id::ZoomIn
            | Id::ZoomOut
            | Id::ActualSize
    )
}

fn encode(key: Key, m: Modifiers) -> Result<String, String> {
    if m.ctrl && !m.command {
        return Err("Use Command instead of Control on Mac.".into());
    }
    let mut value = String::new();
    if m.command {
        value.push_str("cmd+");
    }
    if m.alt {
        value.push_str("alt+");
    }
    if m.shift {
        value.push_str("shift+");
    }
    value.push_str(key.name());
    Ok(value)
}

fn decode(value: &str) -> Result<Shortcut, String> {
    let mut rest = value;
    let mut m = Modifiers::NONE;
    for (prefix, modifier) in [
        ("cmd+", Modifiers::COMMAND),
        ("alt+", Modifiers::ALT),
        ("shift+", Modifiers::SHIFT),
    ] {
        if let Some(s) = rest.strip_prefix(prefix) {
            rest = s;
            m |= modifier;
        }
    }
    let key = Key::from_name(rest).ok_or("Unknown key")?;
    if key == Key::Escape
        || (!m.command
            && matches!(
                key,
                Key::ArrowDown | Key::ArrowUp | Key::ArrowLeft | Key::ArrowRight
            ))
    {
        return Err("Reserved for navigation and dismissal.".into());
    }
    if !m.command
        && !m.alt
        && crate::keyboard_input::QWERTY_PIANO_KEYS
            .iter()
            .any(|&(k, _)| k == key)
    {
        return Err("This key plays a note. Add a command or Alt modifier.".into());
    }
    if m.command && matches!(key, Key::Plus | Key::Equals | Key::Minus | Key::Num0) {
        return Err("Reserved for interface zoom.".into());
    }
    Ok(Shortcut::new(m, key))
}

impl Editor {
    pub fn new(mut preferences: Preferences) -> Self {
        // When a release adds a default, preserve existing user assignments.
        // Explicit conflicts still go through normal keymap validation.
        for bindings in
            std::iter::once(&mut preferences.current).chain(preferences.presets.values_mut())
        {
            let assigned: Vec<_> = Id::ALL
                .iter()
                .copied()
                .filter(|&id| !fixed(id))
                .filter_map(|id| {
                    bindings
                        .get(id.code())?
                        .as_deref()
                        .and_then(|key| decode(key).ok())
                })
                .collect();
            for &id in Id::ALL {
                if !fixed(id)
                    && !bindings.contains_key(id.code())
                    && assigned.iter().any(|key| id.spec().keys.contains(key))
                {
                    bindings.insert(id.code().into(), None);
                }
            }
        }
        let map = Keymap::parse(&preferences.current);
        let mut editor = Self {
            preferences,
            ..Default::default()
        };
        match map {
            Ok(map) => editor.map = Arc::new(map),
            Err(err) => {
                editor.message = Some(format!("{err} Using defaults."));
                editor.preferences.current.clear();
                editor.preferences.active.clear();
            }
        }
        editor
    }

    pub fn install(&self, ctx: &Context) {
        // Quit is rebindable. Do not let egui also close the window on
        // its built-in Cmd/Ctrl+Q after the app has routed this pass.
        ctx.options_mut(|o| o.quit_shortcuts.clear());
        ctx.data_mut(|d| d.insert_temp(slot(), self.map.clone()));
    }

    fn apply(&mut self, bindings: Bindings) -> Result<(), String> {
        let map = Keymap::parse(&bindings)?;
        self.preferences.current = bindings;
        self.map = Arc::new(map);
        self.message = None;
        self.confirm_reset = false;
        Ok(())
    }

    fn change(&mut self, id: Id, change: Change) -> Result<(), String> {
        if fixed(id) {
            return Err("Reserved by the application.".into());
        }
        let mut next = self.preferences.current.clone();
        match change {
            Change::Assign(value) => {
                let binding = decode(&value)?;
                if id.spec().keys == [binding] {
                    next.remove(id.code());
                } else {
                    next.insert(id.code().into(), Some(value));
                }
            }
            Change::Clear if !id.spec().keys.is_empty() => {
                next.insert(id.code().into(), None);
            }
            Change::Clear | Change::Reset => {
                next.remove(id.code());
            }
        }
        self.apply(next)
    }

    pub fn cancel(&mut self) {
        self.recording = None;
        self.name = None;
        self.confirm_reset = false;
        self.message = None;
    }

    // Called before F1 or Escape can dismiss the window.
    fn listen(&mut self, ctx: &Context) -> bool {
        let Some(id) = self.recording else {
            return false;
        };
        let mut stroke = None;
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    repeat,
                    ..
                } => {
                    if !repeat {
                        stroke.get_or_insert((*key, *modifiers));
                    }
                    false
                }
                Event::Copy | Event::Cut | Event::Paste(_) => {
                    self.message = Some("Reserved for the system clipboard.".into());
                    false
                }
                Event::Text(_) => false,
                _ => true,
            })
        });
        if let Some((key, m)) = stroke {
            if key == Key::Escape {
                self.cancel();
            } else {
                match encode(key, m).and_then(|s| self.change(id, Change::Assign(s))) {
                    Ok(()) => self.cancel(),
                    Err(err) => self.message = Some(err),
                }
            }
        }
        true
    }
}

impl DawApp {
    pub(super) fn capture_shortcut(&mut self, ctx: &Context) -> bool {
        let previous = self.shortcuts.map.clone();
        let listening = self.shortcuts.listen(ctx);
        if !Arc::ptr_eq(&previous, &self.shortcuts.map) {
            self.shortcuts.install(ctx);
            self.save_settings();
        }
        listening
    }

    // Commands with no built-in key have no legacy input handler. Dispatch
    // them through the same focus checks and transaction as the palette.
    pub(super) fn extra_shortcut(&self, ctx: &Context) -> Option<Id> {
        let map = &self.shortcuts.map;
        if map.0.is_empty() {
            return None;
        }
        ctx.input_mut(|i| {
            Id::ALL.iter().copied().find(|id| {
                id.spec().keys.is_empty() && map.0.contains_key(id) && map.consume(*id, i)
            })
        })
    }
}

impl Editor {
    fn save_as(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty()
            || ["Default", "Custom"]
                .iter()
                .any(|s| s.eq_ignore_ascii_case(name))
            || self
                .preferences
                .presets
                .keys()
                .any(|s| s.eq_ignore_ascii_case(name))
        {
            return Err("Choose a new preset name.".into());
        }
        self.preferences
            .presets
            .insert(name.into(), self.preferences.current.clone());
        self.preferences.active = name.into();
        self.cancel();
        Ok(())
    }

    fn load(&mut self, name: &str) -> Result<(), String> {
        let bindings = self
            .preferences
            .presets
            .get(name)
            .ok_or("Unknown preset")?
            .clone();
        self.apply(bindings)?;
        self.preferences.active = name.into();
        self.cancel();
        Ok(())
    }

    fn preset_name(&self) -> &str {
        let p = &self.preferences;
        if p.presets.get(&p.active) == Some(&p.current) {
            &p.active
        } else if p.current.is_empty() {
            "Default"
        } else {
            "Custom"
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let mut focus_name = false;
        ui.horizontal_wrapped(|ui| {
            ui.weak("Preset");
            let mut choice = None;
            egui::ComboBox::from_id_salt("shortcut preset")
                .selected_text(self.preset_name())
                .width(154.)
                .show_picker(ui, |ui| {
                    if ui
                        .selectable_label(self.preferences.current.is_empty(), "Default")
                        .clicked()
                    {
                        self.confirm_reset = true;
                    }
                    for name in self.preferences.presets.keys() {
                        if ui
                            .selectable_label(name == self.preset_name(), name)
                            .clicked()
                        {
                            choice = Some(name.clone());
                        }
                    }
                });
            if let Some(name) = choice {
                match self.load(&name) {
                    Ok(()) => changed = true,
                    Err(err) => self.message = Some(err),
                }
            }
            if ui.button("Save as…").clicked() {
                self.cancel();
                self.name = Some(String::new());
                focus_name = true;
            }
            if ui
                .add_enabled(
                    !self.preferences.current.is_empty(),
                    egui::Button::new("Reset all"),
                )
                .clicked()
            {
                self.cancel();
                self.confirm_reset = true;
            }
        });
        if self.confirm_reset {
            ui.horizontal_wrapped(|ui| {
                ui.label("Restore all default shortcuts? Saved presets will stay available.");
                if ui.button("Restore").clicked() {
                    self.apply(Bindings::new())
                        .expect("registry defaults are valid");
                    self.preferences.active.clear();
                    self.cancel();
                    changed = true;
                }
                if ui.button("Cancel").clicked() {
                    self.cancel();
                }
            });
        }
        if let Some(mut name) = self.name.take() {
            ui.horizontal_wrapped(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut name)
                        .hint_text("Preset name")
                        .char_limit(32)
                        .desired_width(180.),
                );
                if focus_name {
                    field.request_focus();
                }
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let save = ui.button("Save").clicked() || enter;
                if ui.button("Cancel").clicked() {
                    self.cancel();
                } else if save {
                    match self.save_as(&name) {
                        Ok(()) => changed = true,
                        Err(err) => {
                            self.message = Some(err);
                            self.name = Some(name);
                        }
                    }
                } else {
                    self.name = Some(name);
                }
            });
        }
        changed
    }

    fn ui(&mut self, ui: &mut egui::Ui, height: f32) -> bool {
        let ctx = ui.ctx().clone();
        let top = ui.cursor().top();
        let mut changed = false;
        let listening = self.recording.is_some();
        ui.add_enabled_ui(!listening, |ui| {
            changed |= self.controls(ui);
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 154.).max(120.);
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .desired_width(width)
                        .hint_text("Search commands or shortcuts"),
                );
                crate::theme::checkbox(ui, &mut self.changed_only, "Modified only");
            });
        });
        if let Some(id) = self.recording {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    theme::role::accent(),
                    format!("Press a shortcut for {}", id.spec().label),
                );
                if ui.button("Cancel (Esc)").clicked() {
                    self.cancel();
                }
            });
        } else {
            ui.weak("Click a shortcut to replace it. Changes save automatically.");
        }
        if let Some(message) = &self.message {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        ui.separator();
        let query = self.query.trim().to_lowercase();
        let mut rows = Vec::new();
        for &id in Id::ALL {
            let modified = self.map.0.contains_key(&id);
            if self.changed_only && !modified {
                continue;
            }
            let keys = self
                .map
                .keys(id)
                .iter()
                .map(|k| display(&ctx, k))
                .collect::<Vec<_>>()
                .join(" / ");
            let group = match id.spec().group {
                crate::commands::Group::General => "General",
                crate::commands::Group::Editing => "Editing",
                crate::commands::Group::Notes => "Piano roll",
                crate::commands::Group::Arrangement => "Arrangement",
                crate::commands::Group::Computer => "Computer",
            };
            if query.is_empty()
                || [id.spec().label, &keys, group]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                rows.push((id, keys, group, modified));
            }
        }
        if rows.is_empty() {
            ui.weak("No matching commands");
            return changed;
        }
        // Keep each group together (stable, so commands keep their order).
        let order = [
            "General",
            "Editing",
            "Piano roll",
            "Arrangement",
            "Computer",
        ];
        rows.sort_by_key(|row| order.iter().position(|g| *g == row.2));
        let wide = ui.available_width() > 660.;
        let key_width = if wide {
            210.
        } else {
            (ui.available_width() - 265.).clamp(90., 160.)
        };
        let remaining = (height - (ui.cursor().top() - top) - 112.).max(96.);
        egui::ScrollArea::vertical()
            .id_salt("shortcut assignments")
            .max_height(remaining)
            .auto_shrink([false, false])
            .show_rows(ui, 30., rows.len(), |ui, range| {
                for idx in range {
                    let (id, keys, group, modified) = &rows[idx];
                    let id = *id;
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 30.),
                        egui::Sense::hover(),
                    );
                    let cell = |x, w| {
                        egui::Rect::from_min_size(
                            egui::pos2(x, rect.top() + 3.),
                            egui::vec2(w, 24.),
                        )
                    };
                    let actions = rect.right() - 130.;
                    let key_x = actions - key_width - 8.;
                    let label_x = rect.left() + if wide { 112. } else { 0. };
                    // Name each group once, on its first row, like the Reference
                    // tab's headings, instead of repeating it down every row.
                    let first_of_group = idx == 0 || rows[idx - 1].2 != *group;
                    if wide && first_of_group {
                        ui.painter().text(
                            egui::pos2(rect.left(), rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            *group,
                            egui::FontId::new(12.0, theme::semibold()),
                            theme::palette::text_muted(),
                        );
                    }
                    let color = if *modified {
                        theme::role::accent()
                    } else {
                        theme::palette::text()
                    };
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(cell(label_x, (key_x - label_x - 8.).max(32.)))
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(id.spec().label).color(color))
                                    .truncate(),
                            );
                        },
                    );
                    let active = self.recording == Some(id);
                    let text = if active {
                        "Listening…"
                    } else if keys.is_empty() {
                        "Assign…"
                    } else {
                        keys
                    };
                    let key_rect = cell(key_x, key_width);
                    if fixed(id) {
                        ui.place(
                            key_rect,
                            egui::Label::new(egui::RichText::new(text).monospace().weak()),
                        )
                        .on_hover_text("Reserved for clipboard, zoom or Escape handling");
                        ui.place(
                            cell(actions, 60.),
                            egui::Label::new(egui::RichText::new("Fixed").weak()),
                        );
                        continue;
                    }
                    let color = if keys.is_empty() && !active {
                        theme::palette::text_muted()
                    } else {
                        theme::role::accent()
                    };
                    let button = egui::Button::new(
                        egui::RichText::new(text)
                            .monospace()
                            .size(12.0)
                            .color(color),
                    )
                    .truncate()
                    .selected(active)
                    .frame(!keys.is_empty() || active);
                    if ui.place(key_rect, button).clicked() && !listening {
                        self.cancel();
                        ctx.memory_mut(|m| m.stop_text_input());
                        self.recording = Some(id);
                    }
                    let clear = !listening
                        && !keys.is_empty()
                        && ui
                            .place(cell(actions, 58.), egui::Button::new("Clear").frame(false))
                            .clicked();
                    let reset = !listening
                        && *modified
                        && ui
                            .place(cell(actions + 62., 60.), egui::Button::new("Reset"))
                            .clicked();
                    if clear || reset {
                        match self.change(id, if clear { Change::Clear } else { Change::Reset }) {
                            Ok(()) => changed = true,
                            Err(err) => self.message = Some(err),
                        }
                    }
                }
            });
        changed
    }
}

impl DawApp {
    pub(super) fn draw_binding_editor(&mut self, ui: &mut egui::Ui, height: f32) {
        if self.shortcuts.ui(ui, height) {
            self.shortcuts.install(ui.ctx());
            self.save_settings();
        }
    }
}

/// Shortcut text for menus, tooltips and the palette. Like
/// [`egui::Context::format_shortcut`], but punctuation keys read as the
/// character itself ("Ctrl+/") instead of egui's key name ("Ctrl+Slash").
pub(crate) fn display(ctx: &egui::Context, shortcut: &egui::KeyboardShortcut) -> String {
    let text = ctx.format_shortcut(shortcut);
    let name = shortcut.logical_key.name();
    // egui spells Minus as the typographic "−", which is not ASCII punctuation;
    // show the key cap's own "-" so Zoom Out reads "Ctrl+-" beside "Ctrl+=".
    let symbol = match shortcut.logical_key {
        egui::Key::Minus => "-",
        key => key.symbol_or_name(),
    };
    let punctuation = symbol.len() == 1 && symbol.bytes().all(|b| b.is_ascii_punctuation());
    match text.strip_suffix(name) {
        Some(prefix) if punctuation && name != symbol => format!("{prefix}{symbol}"),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal_focus::EditorFocus;

    #[test]
    fn zoom_keys_read_as_their_key_caps() {
        let ctx = egui::Context::default();
        let minus = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Minus);
        let equals = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Equals);
        let (minus, equals) = (display(&ctx, &minus), display(&ctx, &equals));
        assert!(minus.ends_with('-') && !minus.contains("Minus"), "{minus}");
        assert!(equals.ends_with('='), "{equals}");
    }

    fn assign(editor: &mut Editor, id: Id, key: &str) {
        editor.change(id, Change::Assign(key.into())).unwrap();
    }

    #[test]
    fn go_to_bar_preserves_legacy_custom_bindings_and_presets() {
        let mut legacy = Preferences::default();
        legacy
            .current
            .insert(Id::Capture.code().into(), Some("cmd+G".into()));
        legacy
            .current
            .insert(Id::Mixer.code().into(), Some("F7".into()));
        legacy.presets.insert("Live".into(), legacy.current.clone());
        let mut editor = Editor::new(legacy);
        assert!(editor.map.matches(Id::Capture, Key::G, Modifiers::COMMAND));
        assert!(editor.map.matches(Id::Mixer, Key::F7, Modifiers::NONE));
        assert!(editor.map.keys(Id::GoToBar).is_empty());
        editor.load("Live").unwrap();
        assert!(editor.map.matches(Id::Capture, Key::G, Modifiers::COMMAND));
        assert!(editor.change(Id::GoToBar, Change::Reset).is_err());
    }

    #[test]
    fn custom_binding_wins_over_a_new_default_outside_go_to_bar() {
        let mut prefs = Preferences::default();
        prefs
            .current
            .insert(Id::Capture.code().into(), Some("Backspace".into()));
        let editor = Editor::new(prefs);
        assert!(
            editor
                .map
                .matches(Id::Capture, Key::Backspace, Modifiers::NONE)
        );
        assert!(editor.map.keys(Id::Delete).is_empty());
    }
    #[test]
    fn conflicts_are_atomic_and_include_secondary_bindings() {
        let mut editor = Editor::default();
        assign(&mut editor, Id::Capture, "F7");
        for key in [
            "cmd+S",
            "cmd+Y",
            "Backspace",
            "F2",
            "Escape",
            "A",
            "Left",
            "cmd+Equals",
        ] {
            assert!(
                editor
                    .change(Id::Capture, Change::Assign(key.into()))
                    .is_err(),
                "{key}"
            );
            assert!(editor.map.matches(Id::Capture, Key::F7, Modifiers::NONE));
        }
        editor.change(Id::Delete, Change::Clear).unwrap();
        assert!(editor.map.keys(Id::Delete).is_empty());
        assign(&mut editor, Id::Capture, "Backspace");
        assert!(editor.change(Id::Delete, Change::Reset).is_err());
        editor.change(Id::Capture, Change::Clear).unwrap();
        editor.change(Id::Delete, Change::Reset).unwrap();
        assert_eq!(editor.map.keys(Id::Delete).len(), 2);
        assert!(editor.preferences.current.is_empty());
    }

    #[test]
    fn named_presets_survive_settings_round_trip_and_keep_independent_copies() {
        let mut editor = Editor::default();
        assign(&mut editor, Id::Capture, "cmd+shift+F7");
        editor.save_as("Studio").unwrap();
        assign(&mut editor, Id::Capture, "F9");
        assert!(editor.save_as(" studio ").is_err());
        editor.save_as("Stage").unwrap();
        let saved = crate::app_settings::AppSettings {
            shortcuts: editor.preferences,
            ..Default::default()
        };
        let json = serde_json::to_string(&saved).unwrap();
        let restored: crate::app_settings::AppSettings = serde_json::from_str(&json).unwrap();
        let mut editor = Editor::new(restored.shortcuts);
        assert_eq!(editor.preset_name(), "Stage");
        assert!(editor.map.matches(Id::Capture, Key::F9, Modifiers::NONE));
        editor.load("Studio").unwrap();
        assert!(editor.map.matches(
            Id::Capture,
            Key::F7,
            Modifiers::COMMAND | Modifiers::SHIFT | Modifiers::CTRL
        ));
        assert!(!editor.map.matches(Id::Capture, Key::F7, Modifiers::COMMAND));
    }

    fn input(key: Key, modifiers: Modifiers) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 800.),
            )),
            events: vec![
                Event::ModifiersChanged(modifiers),
                Event::Key {
                    key,
                    physical_key: None,
                    modifiers,
                    pressed: true,
                    repeat: false,
                },
                Event::Key {
                    key,
                    physical_key: None,
                    modifiers,
                    pressed: false,
                    repeat: false,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn keyboard_layout_menu_and_tooltip_bindings_match_key_events() {
        for os in [
            egui::os::OperatingSystem::Windows,
            egui::os::OperatingSystem::Mac,
        ] {
            let ctx = Context::default();
            ctx.set_os(os);
            let editor = Editor::default();
            editor.install(&ctx);
            for &id in Id::ALL {
                let keys = editor.map.keys(id);
                let label = id.spec().label;
                if keys.is_empty() {
                    assert!(id.shortcut(&ctx).is_empty());
                    assert_eq!(id.hint(&ctx, label), label);
                    continue;
                }
                let primary = display(&ctx, &keys[0]);
                assert_eq!(id.shortcut(&ctx), primary);
                assert_eq!(id.hint(&ctx, label), format!("{label} ({primary})"));
                for shortcut in keys {
                    let mut mods = shortcut.modifiers;
                    if mods.command {
                        mods.mac_cmd = os == egui::os::OperatingSystem::Mac;
                        mods.ctrl = !mods.mac_cmd;
                    }
                    let key = shortcut.logical_key;
                    let mut output = ctx.run_ui(input(key, mods), |_| {
                        let matches: Vec<_> = Id::ALL
                            .iter()
                            .copied()
                            .filter(|&other| editor.map.matches(other, key, mods))
                            .collect();
                        assert_eq!(matches, [id], "{os:?} {label}");
                        assert!(id.consume(&ctx), "{os:?} {label}");
                        assert!(!id.consume(&ctx), "{os:?} {label}");
                    });
                    output.textures_delta.clear();
                }
            }
        }
    }

    #[test]
    fn keyboard_layout_remapped_quit_follows_the_menu_not_eguis_default() {
        let ctx = Context::default();
        ctx.set_os(egui::os::OperatingSystem::Windows);
        let mut app = DawApp::new();
        assign(&mut app.shortcuts, Id::Quit, "alt+F8");
        app.shortcuts.install(&ctx);
        let mut closes = |key, mods| {
            let mut output = ctx.run_ui(input(key, mods), |ui| {
                app.handle_keyboard_input(ui.ctx(), 0.)
            });
            output.textures_delta.clear();
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::Close))
        };
        assert_eq!(Id::Quit.shortcut(&ctx), "Alt+F8");
        assert!(closes(Key::F8, Modifiers::ALT));
        assert!(!closes(Key::Q, Modifiers::COMMAND));
    }

    #[test]
    fn recording_rejects_conflicts_and_escape_cancels_without_dispatch() {
        let ctx = Context::default();
        let mut editor = Editor {
            recording: Some(Id::Capture),
            ..Default::default()
        };
        let record = |editor: &mut Editor, key, m| {
            ctx.run_ui(input(key, m), |ui| {
                editor.listen(ui.ctx());
                assert!(!ui.input(|i| i.key_pressed(key)));
            })
            .textures_delta
            .clear();
        };
        record(&mut editor, Key::S, Modifiers::COMMAND | Modifiers::CTRL);
        assert!(editor.message.as_ref().unwrap().contains("Save Project"));
        record(&mut editor, Key::Escape, Modifiers::NONE);
        assert!(editor.recording.is_none());
        assert!(editor.map.keys(Id::Capture).is_empty());
        editor.recording = Some(Id::Capture);
        record(&mut editor, Key::F7, Modifiers::COMMAND | Modifiers::CTRL);
        assert!(editor.map.matches(Id::Capture, Key::F7, Modifiers::COMMAND));
    }

    #[test]
    fn clicking_an_assignment_and_typing_changes_the_displayed_binding() {
        let ctx = Context::default();
        theme::install(&ctx);
        let mut editor = Editor {
            query: "Play / Pause".into(),
            ..Default::default()
        };
        let draw = |editor: &mut Editor, events| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                editor.listen(ui.ctx());
                editor.ui(ui, 580.);
            });
            output.textures_delta.clear();
            output.shapes
        };
        let locate = |editor: &mut Editor, label: &str| {
            draw(editor, vec![])
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing button {label}"))
        };
        let click = |editor: &mut Editor, label: &str| {
            let pos = locate(editor, label);
            for pressed in [true, false] {
                draw(
                    editor,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        draw(&mut editor, vec![]);
        click(&mut editor, "Space");
        assert_eq!(editor.recording, Some(Id::Play));
        draw(&mut editor, input(Key::F9, Modifiers::NONE).events);
        assert!(editor.recording.is_none());
        locate(&mut editor, "F9");
        click(&mut editor, "Clear");
        assert!(editor.map.keys(Id::Play).is_empty());
        click(&mut editor, "Reset");
        locate(&mut editor, "Space");
        assert!(editor.preferences.current.is_empty());
    }

    #[test]
    fn project_shortcuts_use_the_picker_and_unsaved_changes_guard() {
        use crate::project_files::{FilePicker, ProjectAction};
        for key in [Key::N, Key::O] {
            let mut app = DawApp::new();
            app.project.name = "Unsaved song".into();
            app.update_dirty_state();
            let ctx = Context::default();
            ctx.run_ui(input(key, Modifiers::COMMAND), |_| {
                app.handle_keyboard_input(&ctx, 0.0);
            })
            .textures_delta
            .clear();
            assert_eq!(app.project.name, "Unsaved song");
            if key == Key::N {
                assert!(matches!(app.files.pending_action, Some(ProjectAction::New)));
            } else {
                assert!(matches!(app.files.picker, Some(FilePicker::OpenProject)));
            }
        }
    }

    #[test]
    fn custom_shortcuts_follow_editor_focus_dialogs_and_undo() {
        let mut app = DawApp::new();
        app.apply_capture_scenario(crate::capture::Scenario::Demo);
        app.shortcuts = Editor::default();
        assign(&mut app.shortcuts, Id::ClearClip, "F7");
        assign(&mut app.shortcuts, Id::MidiLearn, "alt+F8");
        let ctx = Context::default();
        theme::install(&ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let mut press = |app: &mut DawApp, key, m| {
            ctx.run_ui(input(key, m), |ui| eframe::App::ui(app, ui, &mut frame))
                .textures_delta
                .clear();
        };
        press(&mut app, Key::M, Modifiers::COMMAND);
        assert!(!app.midi_learn.mode);
        press(&mut app, Key::F8, Modifiers::ALT);
        assert!(app.midi_learn.mode);
        press(&mut app, Key::F8, Modifiers::ALT);
        let before = app.project.tracks[0].clips[0].notes.clone();
        assert!(!before.is_empty());
        app.focus.editor = EditorFocus::Timeline;
        press(&mut app, Key::F7, Modifiers::NONE);
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
        app.focus.editor = EditorFocus::PianoRoll;
        app.layout.show_shortcuts = true;
        press(&mut app, Key::F7, Modifiers::NONE);
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
        app.layout.show_shortcuts = false;
        press(&mut app, Key::F7, Modifiers::NONE);
        assert!(app.project.tracks[0].clips[0].notes.is_empty());
        press(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(app.project.tracks[0].clips[0].notes, before);
    }
}
