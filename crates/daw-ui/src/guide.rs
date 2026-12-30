//! Help ▸ Quick Guide: the core workflows in a few lines each, with buttons
//! that run the command being described. It points at features where they
//! live instead of explaining every control.

use eframe::egui;

use crate::theme::{self, palette};
use crate::{CommandId as Id, DawApp};

/// One workflow: a title, a few short steps, and the commands it leads to.
struct Topic {
    title: &'static str,
    steps: &'static [&'static str],
    commands: &'static [Id],
}

const TOPICS: &[Topic] = &[
    Topic {
        title: "Bring sounds in",
        steps: &[
            "Open the Browser for the Starter Sounds or your own folders. Drag a sample onto a track, or drop files from your file manager.",
            "In Instruments > Presets, use Up and Down to hear sounds. Star favorites, then choose Replace or + Track to use one.",
            "Add instruments and effects in Devices or with + FX on a mixer strip.",
        ],
        commands: &[Id::SampleBrowser, Id::ImportAudio, Id::AddTrack],
    },
    Topic {
        title: "Record",
        steps: &[
            "Select the track to record: arming follows it. For a microphone or guitar, use Track > Add Audio Track, then choose the input under I/O & Routing.",
            "Press Record. The button beside it holds count-in, pre-roll, punch and metronome level, and shows which are on.",
            "Recording over a clip replaces it there and keeps the old one as an earlier take.",
            "Played something good without recording? Transport > Capture keeps the phrase, and Idea History brings back earlier ones.",
        ],
        commands: &[
            Id::AddAudioTrack,
            Id::Record,
            Id::Capture,
            Id::IdeaHistory,
            Id::AudioSettings,
        ],
    },
    Topic {
        title: "Edit clips",
        steps: &[
            "Double-click an empty lane to make a MIDI clip. Double-click a clip, or press Enter, to edit it below.",
            "Alt-click a clip to split it at the mouse, or split at the playhead.",
            "Ctrl/⌘-drag a clip to copy it. Ctrl/⌘+Shift-drag to the right repeats a phrase.",
        ],
        commands: &[Id::CreateClip, Id::Split, Id::RepeatToLoopEnd],
    },
    Topic {
        title: "Build a variation",
        steps: &[
            "In View > Patterns, choose a pattern. Loop Pattern plays its range with the rest of the mix.",
            "In Playlist, drag a pattern to a free bar or use Paint to repeat it. Escape cancels a drag.",
            "Choose a free bar and Make Variation to edit a separate copy. Check EDITING for the bar and ARMED for the recording track.",
        ],
        commands: &[Id::LoopPattern, Id::MakeVariation],
    },
    Topic {
        title: "Arrange a song",
        steps: &[
            "Click + beside Sections to start a section at the playhead. Double-click a section to rename it.",
            "Drag a section to move its music on every track. Hold Alt while dropping to copy it.",
            "Right-click a track to rename, color, duplicate or move it into a folder.",
        ],
        commands: &[Id::GoToBar, Id::AddMarker],
    },
    Topic {
        title: "Mix",
        steps: &[
            "Open the Mixer for faders, inserts and sends. + FX on a strip adds an effect; HPF clears low rumble.",
            "Add a reverb return, then raise each track's send.",
            "Sends on Faders turns every fader into one return's send level.",
        ],
        commands: &[Id::Mixer, Id::ReverbReturn],
    },
    Topic {
        title: "Finish",
        steps: &[
            "Export the song, separate stems, or MIDI.",
            "Collect All Media & Save copies every file the project uses into its folder.",
        ],
        commands: &[Id::ExportAudio, Id::ExportStems, Id::CollectMedia],
    },
];

impl DawApp {
    pub(super) fn draw_guide_window(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.layout.show_guide {
            return;
        }
        let mut open = true;
        let mut run = None;
        let width = (ctx.content_rect().width() - 48.0).clamp(360.0, 720.0);
        let height = (ctx.content_rect().height() - 80.0).max(300.0);
        egui::Window::new(crate::theme::window_title("Quick Guide"))
            .id(crate::modal_focus::Window::Guide.id())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_size([width, height])
            .max_width(width)
            .max_height(height)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height((height - 72.0).max(180.0))
                    .show(ui, |ui| {
                        // Keep wrapped text clear of the floating scrollbar.
                        ui.set_max_width(ui.available_width() - 16.0);
                        for topic in TOPICS {
                            ui.label(theme::heading(topic.title));
                            for step in topic.steps {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("•  {step}"))
                                            .color(palette::text_muted()),
                                    )
                                    .wrap(),
                                );
                            }
                            ui.horizontal_wrapped(|ui| {
                                for &id in topic.commands {
                                    let enabled = self.command_enabled(id, ctx);
                                    if ui.add_enabled(enabled, id.button(ctx)).clicked() {
                                        run = Some(id);
                                    }
                                }
                            });
                            ui.add_space(10.0);
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new("Anything else:").color(palette::text_muted()),
                            );
                            for id in [Id::FindCommand, Id::Shortcuts] {
                                if ui.add(id.button(ctx)).clicked() {
                                    run = Some(id);
                                }
                            }
                        });
                    });
            });
        if let Some(id) = run {
            // Get out of the way so the result is visible.
            open = false;
            self.run_command(id, ctx, ui_time);
        }
        if !open {
            self.layout.show_guide = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_guide_command_is_reachable_from_the_menus_or_search() {
        for topic in TOPICS {
            assert!(!topic.steps.is_empty(), "{} has no steps", topic.title);
            for id in topic.commands {
                assert!(Id::ALL.contains(id), "{id:?} is not a listed command");
            }
        }
    }

    #[test]
    fn guide_opens_from_help_and_closes_after_running_a_command() {
        let mut app = DawApp::new();
        let ctx = egui::Context::default();
        app.run_command(Id::Guide, &ctx, 0.0);
        assert!(app.layout.show_guide);
        app.run_command(Id::Guide, &ctx, 0.0);
        assert!(!app.layout.show_guide);
    }
}
