use super::*;

/// Row index of `pitch` within `visible` (descending). Invisible pitches fall
/// back to their piano-roll row so scroll targets stay sane.
pub(super) fn pitch_row(pitch: u8, visible: &[u8]) -> usize {
    let pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
    visible
        .iter()
        .position(|&p| p == pitch)
        .unwrap_or_else(|| usize::from(MAX_PITCH - pitch))
}

/// Row containing `y` (0 = `visible[0]` at the top), clamped to `row_count`.
pub(super) fn y_to_row(grid_top: f32, y: f32, row_height: f32, row_count: usize) -> usize {
    if row_count == 0 {
        return 0;
    }
    ((y - grid_top) / row_height.max(f32::EPSILON))
        .floor()
        .clamp(0.0, (row_count - 1) as f32) as usize
}

pub(super) fn pitch_to_y(grid_top: f32, pitch: u8, row_height: f32, visible: &[u8]) -> f32 {
    grid_top + pitch_row(pitch, visible) as f32 * row_height
}

pub(super) fn y_to_pitch(grid_top: f32, y: f32, row_height: f32, visible: &[u8]) -> u8 {
    if visible.is_empty() {
        return 60;
    }
    visible[y_to_row(grid_top, y, row_height, visible.len())]
}

pub(super) fn x_to_tick(grid_left: f32, x: f32, px_per_tick: f32) -> u64 {
    ((x - grid_left).max(0.0) / px_per_tick.max(f32::MIN_POSITIVE)).round() as u64
}

/// Thinnest a note is drawn. Framing a wide pitch range in a short pane can
/// make rows thinner than this; notes then overlap rows but stay visible.
pub(super) const MIN_NOTE_HEIGHT: f32 = 3.0;

pub(super) fn note_rect(
    note: &MidiNote,
    grid_rect: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
) -> egui::Rect {
    let x0 = grid_rect.left() + (note.start_tick as f32) * px_per_tick;
    let w = ((note.duration_ticks as f32) * px_per_tick).max(6.0);
    let y0 = pitch_to_y(grid_rect.top(), note.pitch, row_height, visible);
    let (mut top, mut bottom) = (y0 + 1.0, y0 + (row_height - 1.0).max(row_height * 0.8));
    if bottom - top < MIN_NOTE_HEIGHT {
        let middle = y0 + row_height * 0.5;
        top = middle - MIN_NOTE_HEIGHT * 0.5;
        bottom = middle + MIN_NOTE_HEIGHT * 0.5;
    }
    egui::Rect::from_min_max(egui::pos2(x0, top), egui::pos2(x0 + w, bottom))
}

pub(super) fn find_note_hit<'a>(
    notes: &'a [MidiNote],
    grid_rect: egui::Rect,
    px_per_tick: f32,
    row_height: f32,
    visible: &[u8],
    drum_kit: bool,
    pos: egui::Pos2,
) -> Option<(&'a MidiNote, bool)> {
    // Drum-kit rows are short-stroked: widen the hitbox on the left in
    // DrumKit mode so notes are grabbable at their head. The caller passes
    // the view mode explicitly (pitch-list equality misfires).
    if visible.is_empty() || !grid_rect.contains(pos) {
        return None;
    }
    let pitch = y_to_pitch(grid_rect.top(), pos.y, row_height, visible);
    for note in notes.iter().rev() {
        if note.pitch > MAX_PITCH || note.pitch != pitch {
            continue;
        }
        let nr = note_rect(note, grid_rect, px_per_tick, row_height, visible);
        let hit_rect = if drum_kit {
            egui::Rect::from_min_max(
                egui::pos2((nr.left() - 6.0).max(grid_rect.left()), nr.top()),
                nr.max,
            )
        } else {
            nr
        };
        if hit_rect.x_range().contains(pos.x) {
            let handle_w = (nr.width() * 0.35).clamp(3.0, 8.0);
            let is_resize = pos.x >= nr.right() - handle_w;
            return Some((note, is_resize));
        }
    }
    None
}
