use eframe::egui;

use crate::{DawApp, dialog_keyboard_id};

/// Returns `true` if any modal or floating settings dialog owns keyboard input.
pub(crate) fn any_dialog_blocks_shortcuts(app: &DawApp, ctx: &egui::Context) -> bool {
    app.files.blocks_editor_keys()
        || app.show_audio_settings
        || app.audio_to_midi.open
        || app.show_shortcuts
        || ctx.data(|d| d.get_temp::<bool>(dialog_keyboard_id()).unwrap_or(false))
}

/// Call once inside any modal/dialog window while open to block arrangement/transport shortcuts.
pub(crate) fn claim_modal_keyboard(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(dialog_keyboard_id(), true));
}

/// Returns `true` if `Escape` was pressed and should close the innermost dialog (never firing
/// while a popup/dropdown menu or text field owns Escape).
pub(crate) fn escape_closes_dialog(app: &DawApp, ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && !ctx.text_edit_focused()
        && !ctx.any_popup_open()
        && !app.popup_open_last_frame
}
