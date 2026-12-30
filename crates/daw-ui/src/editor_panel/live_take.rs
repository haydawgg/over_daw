//! What a singer needs to see during a take: the level, the time and the sound arriving.

use super::theme::{palette, role};
use crate::egui;

/// Seconds of the take the waveform shows; older sound scrolls off the left.
const WINDOW_SECS: f32 = 12.0;
/// The most a quiet take is enlarged, so a noisy room doesn't look like singing.
const MAX_ZOOM: f32 = 6.0;

fn to_db(peak: f32) -> f32 {
    20.0 * peak.max(1e-6).log10()
}

/// The input level on the mixer's dB scale, with its number.
pub(super) fn input_meter(ui: &mut egui::Ui, peak: f32) {
    let db = to_db(peak);
    let text = if db < -60.0 {
        "-∞ dB".to_owned()
    } else {
        format!("{db:.1} dB")
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(260.0, 24.0), egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, "Input level")
    });
    response.on_hover_text("Aim for the green, with the loudest parts around -12 to -6 dB");
    let painter = ui.painter();
    let bar = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 100.0, rect.center().y),
        egui::vec2(200.0, 8.0),
    );
    painter.rect_filled(bar, 0.0, palette::bg3());
    crate::mixer::paint_zoned_level(painter, bar, peak, false);
    painter.text(
        egui::pos2(bar.right() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::monospace(12.0),
        palette::text_muted(),
    );
}

/// How loud the take has been, in words that say what to do about it.
fn loudness(peak: f32) -> (String, bool) {
    if peak >= 0.99 {
        ("Too loud: turn the input down".to_owned(), true)
    } else if peak < 0.001 {
        ("No sound yet".to_owned(), false)
    } else {
        (format!("Loudest so far {:.1} dB", to_db(peak)), false)
    }
}

/// The part of `peaks` the view shows, and the time in seconds at its left edge.
fn window(peaks: &[f32], secs_per_peak: f32) -> (&[f32], f32) {
    let shown = (WINDOW_SECS / secs_per_peak) as usize;
    let skipped = peaks.len().saturating_sub(shown);
    (&peaks[skipped..], skipped as f32 * secs_per_peak)
}

/// The take so far, filling the rest of the editor.
pub(super) fn live_take(ui: &mut egui::Ui, peaks: &[f32], rate: u32) {
    let secs_per_peak = crate::recording::RECORDING_PEAK_FRAMES as f32 / rate.max(1) as f32;
    let loudest = peaks.iter().fold(0.0_f32, |a, &b| a.max(b));
    let length = peaks.len() as f32 * secs_per_peak;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{}:{:04.1}", length as u32 / 60, length % 60.0))
                .monospace()
                .size(24.0)
                .color(palette::text()),
        );
        let (text, warn) = loudness(loudest);
        ui.label(egui::RichText::new(text).color(if warn {
            role::REC_EDGE
        } else {
            palette::text_muted()
        }));
    });
    let size = ui.available_size();
    if size.y < 40.0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, role::wave_well());
    let (shown, start) = window(peaks, secs_per_peak);
    let px_per_sec = rect.width() / WINDOW_SECS;
    let mut second = start.ceil();
    while second <= start + WINDOW_SECS {
        let x = rect.left() + (second - start) * px_per_sec;
        painter.vline(x, rect.y_range(), (1.0, palette::line_soft()));
        if (second as u32).is_multiple_of(2) {
            painter.text(
                egui::pos2(x + 4.0, rect.top() + 3.0),
                egui::Align2::LEFT_TOP,
                format!("{}:{:02}", second as u32 / 60, second as u32 % 60),
                egui::FontId::proportional(10.5),
                palette::text_faint(),
            );
        }
        second += 1.0;
    }
    let mid = rect.center().y;
    painter.hline(rect.x_range(), mid, (1.0, palette::line()));
    let half = rect.height() * 0.5 - 18.0;
    let zoom = crate::audio_clip_editor::fit_height(loudest).min(MAX_ZOOM);
    let step = secs_per_peak * px_per_sec;
    // One column per point, so neighbouring columns always touch.
    for column in 0..(shown.len() as f32 * step) as usize {
        let first = (column as f32 / step) as usize;
        let last = (((column + 1) as f32 / step).ceil() as usize).clamp(first + 1, shown.len());
        let peak = shown[first..last].iter().fold(0.0_f32, |a, &b| a.max(b));
        let x = rect.left() + column as f32 + 0.5;
        let height = ((peak * zoom).min(1.0) * half).max(0.5);
        let color = if peak >= 0.99 {
            role::REC_EDGE
        } else {
            role::REC_WAVE
        };
        painter.vline(x, (mid - height)..=(mid + height), (1.0, color));
    }
    // Where the sound is arriving.
    let now = rect.left() + shown.len() as f32 * step;
    painter.vline(now, rect.y_range(), (2.0, role::REC_EDGE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_take_scrolls_and_a_short_one_starts_at_zero() {
        let peaks = vec![0.5; 3_000];
        let (shown, start) = window(&peaks[..100], 0.01);
        assert_eq!((shown.len(), start), (100, 0.0));
        let (shown, start) = window(&peaks, 0.01);
        assert!((1_199..=1_200).contains(&shown.len()));
        assert!((start - 18.0).abs() < 0.05);
    }

    #[test]
    fn only_a_clipped_take_warns() {
        assert!(loudness(1.0).1);
        assert!(!loudness(0.5).1);
        assert!(loudness(0.5).0.contains("-6.0 dB"));
        assert!(!loudness(0.0).1);
    }
}
