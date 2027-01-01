//! Command identity, platform shortcuts and presentation shared by all UI surfaces.
use super::*;
use CommandId::*;
use egui::{Key, KeyboardShortcut as Shortcut, Modifiers, gui_zoom::kb_shortcuts as zoom};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    General,
    Arrangement,
    Editing,
    Notes,
    Computer,
}

const fn plain(k: Key) -> Shortcut {
    Shortcut::new(Modifiers::NONE, k)
}
const fn cmd(k: Key) -> Shortcut {
    Shortcut::new(Modifiers::COMMAND, k)
}
const fn alt(k: Key) -> Shortcut {
    Shortcut::new(Modifiers::ALT, k)
}
const fn shifted(k: Key) -> Shortcut {
    Shortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), k)
}

pub(crate) struct CommandSpec {
    pub label: &'static str,
    pub group: Group,
    pub keys: &'static [Shortcut],
}

// Generate both the ordered catalog and an exhaustive lookup from one declaration.
macro_rules! commands {
    ($($(#[$meta:meta])* $id:ident, $group:ident, $label:literal $(, $key:expr)*;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub(crate) enum CommandId { $($(#[$meta])* $id,)+ }

        impl CommandId {
            pub const ALL: &'static [Self] = &[$($(#[$meta])* Self::$id,)+];
            pub fn code(self) -> &'static str { match self { $($(#[$meta])* Self::$id => stringify!($id),)+ } }
            pub fn spec(self) -> CommandSpec {
                match self {
                    $($(#[$meta])* Self::$id => { const KEYS: &[Shortcut] = &[$($key,)*]; CommandSpec { label: $label, group: Group::$group, keys: KEYS } },)+
                }
            }
        }
    }
}

commands! {
    Play, General, "Play / Pause", plain(Key::Space);
    Stop, General, "Stop and Rewind", plain(Key::Home);
    Record, General, "Record Armed Tracks", plain(Key::R);
    Capture, General, "Capture Recent MIDI";
    IdeaHistory, General, "Idea History";
    Metronome, General, "Toggle Metronome", plain(Key::C);
    ToggleLoop, General, "Toggle Loop", plain(Key::Slash);
    TogglePunch, General, "Toggle Auto Punch";
    PunchSelection, General, "Set Punch Range from Selected Clips";
    PunchInPlayhead, General, "Set Punch In at Playhead";
    PunchOutPlayhead, General, "Set Punch Out at Playhead";
    MasterReverb, General, "Add Master Reverb";
    MasterDelay, General, "Add Master Delay";
    ReleaseNotes, General, "Release All Notes", plain(Key::Escape);
    AddTrack, Arrangement, "Add Track", cmd(Key::T);
    AddAudioTrack, General, "Add Audio Track", shifted(Key::T);
    DuplicateTrack, Arrangement, "Duplicate Track", shifted(Key::D);
    MuteTrack, General, "Mute / Unmute Track", alt(Key::M);
    SoloTrack, General, "Solo / Unsolo Track", alt(Key::S);
    ArmTrack, General, "Arm / Disarm Track", alt(Key::R);
    ArmFollows, General, "Arm Follows Selection";
    RenameTrack, Arrangement, "Rename Track";
    Delete, Editing, "Delete Selection", plain(Key::Delete), plain(Key::Backspace);
    DeleteTrack, Arrangement, "Delete Track";
    SaveTrackTemplate, Arrangement, "Save as Track Template";
    MoveTrackUp, Arrangement, "Move Track Up";
    MoveTrackDown, Arrangement, "Move Track Down";
    HideAutomation, Arrangement, "Hide Track Automation";
    ReverbReturn, General, "Add Reverb Return";
    DelayReturn, General, "Add Delay Return";
    GroupBus, General, "Add Group Bus";
    AddVca, General, "Add VCA Fader";
    CreateSubmix, General, "Create Submix…";
    NewPattern, General, "New Step Pattern";
    ConvertPattern, General, "Convert Step Pattern to MIDI";
    CreateClip, General, "Create MIDI Clip";
    GoToBar, General, "Go to Bar…", cmd(Key::G);
    AddMarker, Arrangement, "Add Marker", plain(Key::M);
    VolumeAutomation, General, "Toggle Volume Automation";
    GhostNotes, General, "Toggle Ghost Notes";
    InstrumentParameters, General, "Open Instrument Parameters";
    EffectParameters, General, "Open Effect Parameters";
    ScanPlugins, General, "Scan Plug-ins";
    OpenProject, General, "Open Project", cmd(Key::O);
    Save, General, "Save Project", cmd(Key::S);
    OpenDemo, General, "Open Demo";
    StartScreen, General, "Start Screen…";
    ImportAudio, General, "Import Audio";
    #[cfg(feature = "youtube")]
    ImportYouTube, General, "Import YouTube Audio as MP3";
    ImportMidi, General, "Import MIDI";
    ExportAudio, General, "Export Audio", shifted(Key::E);
    ExportStems, General, "Export Stems";
    ExportMidi, General, "Export MIDI";
    Undo, General, "Undo", cmd(Key::Z);
    Redo, General, "Redo", shifted(Key::Z), cmd(Key::Y);
    Mixer, General, "Show Mixer", cmd(Key::Num2);
    Arrangement, General, "Show Arrangement", cmd(Key::Num1);
    ChooseReference, General, "Choose Reference Audio…";
    ToggleReference, General, "Switch A/B Reference Monitoring";
    ClearReference, General, "Clear Reference Audio";
    SoundField, General, "Mixer: Sound Field";
    CueDesk, General, "Sections: Cue Desk";
    Reliability, General, "Session Reliability";
    InputSettings, General, "Audio Input Settings";
    SetTempo, General, "Set Tempo";
    ShareMp3, General, "Export MP3";
    OpenPiano, General, "Open Piano Roll";
    ShowDevices, General, "Show Devices";
    DrumTrack, General, "Add Drum Track";
    AudioSettings, General, "Audio Settings";
    Shortcuts, General, "Keyboard Shortcuts", plain(Key::F1);
    Guide, General, "Quick Guide";
    SampleBrowser, General, "Toggle Browser", cmd(Key::B);
    CollectMedia, General, "Collect All Media…";
    #[cfg(feature = "youtube")]
    AudioToMidi, General, "Import Audio / YouTube to MIDI…";
    #[cfg(not(feature = "youtube"))]
    AudioToMidi, General, "Import Audio to MIDI…";
    Freeze, General, "Freeze / Unfreeze Track";
    Bounce, General, "Bounce Track to Audio on New Track";
    BounceInPlace, General, "Bounce Track in Place";
    ToggleDevices, General, "Switch Clip Editor / Devices", Shortcut::new(Modifiers::SHIFT, Key::Tab);
    DevicesUnderEditor, General, "Devices Under Clip Editor";
    Inspector, General, "Toggle Track Inspector";
    TempoLane, General, "Toggle Tempo Lane";
    Tuner, General, "Toggle Chromatic Tuner";
    MidiLearn, General, "Toggle MIDI Learn Mode", cmd(Key::M);
    KeyboardPanel, General, "Toggle Piano Keyboard";
    SplitIntoStems, General, "Split into Stems";
    ExtractGuitar, General, "Extract Guitar (noncommercial)";
    SliceToDrumRack, General, "Slice to Drum Rack";
    ConsolidateClip, General, "Consolidate";
    StripSilence, General, "Strip Silence…";
    RecordingTempo, General, "Set Tempo from Recording…";
    TranscribeClip, General, "Transcribe Clip to MIDI";
    TranscribeDrums, General, "Transcribe Clip as Drums";
    SliceSampler, General, "Slice Audio Clip to Sampler";
    WorkspaceArrange, General, "Layout: Tracking", plain(Key::F3);
    WorkspaceEdit, General, "Layout: Editing", plain(Key::F4);
    WorkspaceMix, General, "Layout: Mixing", plain(Key::F5);
    WorkspaceFocus, General, "Layout: Focus", plain(Key::F6);
    NewProject, General, "New Project", cmd(Key::N);
    SaveAs, General, "Save As…", shifted(Key::S);
    Quit, General, "Quit", cmd(Key::Q);
    ClearSolo, General, "Clear Solo";
    ClearRecent, General, "Clear Recent Projects";
    MissingMedia, General, "Missing Media…";
    FindCommand, General, "Find a Command…", cmd(Key::K);
    ZoomIn, General, "Zoom In", zoom::ZOOM_IN_SECONDARY, zoom::ZOOM_IN;
    ZoomOut, General, "Zoom Out", zoom::ZOOM_OUT;
    ActualSize, General, "Actual Size", zoom::ZOOM_RESET;
    Overview, General, "Song Overview";
    ClockTime, General, "Show Time as Minutes:Seconds";
    Tips, General, "Tips Strip";
    ReduceMotion, General, "Reduce Motion";
    Appearance, General, "Appearance…";
    FullScreen, General, "Full Screen", plain(Key::F11);
    Rename, Arrangement, "Rename Clip or Track", plain(Key::F2);
    EditClip, Arrangement, "Edit Clip", plain(Key::Enter);
    RepeatToLoopEnd, Arrangement, "Repeat Clips to Loop End";
    MakeVariation, Arrangement, "Make Variation", alt(Key::V);
    DuplicateLinked, Arrangement, "Duplicate Linked", alt(Key::D);
    LinkClips, Arrangement, "Link Matching Clips";
    MakeIndependent, Arrangement, "Make Linked Clips Independent";
    LoopPattern, Arrangement, "Loop Pattern";
    LoopSelection, Arrangement, "Loop Selection", cmd(Key::L);
    Split, Arrangement, "Split at Playhead", cmd(Key::E);
    Join, Arrangement, "Join MIDI Clips", cmd(Key::J);
    MuteClip, Arrangement, "Mute / Unmute Clips", plain(Key::Num0);
    PreviousMarker, Arrangement, "Previous Marker", cmd(Key::ArrowLeft);
    NextMarker, Arrangement, "Next Marker", cmd(Key::ArrowRight);
    InsertSilence, Arrangement, "Insert Loop Length as Silence";
    DeleteTime, Arrangement, "Delete Loop Time (Ripple)";
    DuplicateTime, Arrangement, "Duplicate Time (Ripple All Tracks)";
    LoopClip, Arrangement, "Toggle Clip Looping";
    ExpandTakes, Arrangement, "Expand Takes";
    FlattenTake, Arrangement, "Flatten Active Take";
    FollowTempo, Arrangement, "Toggle Follow Project Tempo";
    ReverseAudio, Arrangement, "Reverse Audio";
    NormalizeAudio, Arrangement, "Normalize Audio";
    PitchUpOctave, Arrangement, "Pitch Up an Octave";
    PitchUp, Arrangement, "Pitch Up a Semitone";
    PitchDown, Arrangement, "Pitch Down a Semitone";
    PitchDownOctave, Arrangement, "Pitch Down an Octave";
    Stretch50, Arrangement, "Time-Stretch 50%";
    Stretch75, Arrangement, "Time-Stretch 75%";
    Stretch150, Arrangement, "Time-Stretch 150%";
    Stretch200, Arrangement, "Time-Stretch 200%";
    SelectAll, Editing, "Select All", cmd(Key::A);
    Copy, Editing, "Copy", cmd(Key::C);
    Cut, Editing, "Cut", cmd(Key::X);
    Paste, Editing, "Paste", cmd(Key::V);
    Duplicate, Editing, "Duplicate", cmd(Key::D);
    Quantize, Notes, "Quantize Notes", plain(Key::Q);
    Chop, Notes, "Chop Notes", cmd(Key::U);
    Legato, Notes, "Legato";
    Humanize, Notes, "Humanize";
    StrumDown, Notes, "Strum Down";
    StrumUp, Notes, "Strum Up";
    DoubleSpeed, Notes, "Double Speed";
    HalfSpeed, Notes, "Half Speed";
    ReverseNotes, Notes, "Reverse Notes";
    Invert, Notes, "Invert Pitches";
    TransposeSelectedDown, Notes, "Transpose Selected Down 1 Semitone";
    TransposeSelectedUp, Notes, "Transpose Selected Up 1 Semitone";
    TransposeClipDown, Notes, "Transpose Whole Clip Down 1 Semitone";
    TransposeClipUp, Notes, "Transpose Whole Clip Up 1 Semitone";
    ClearClip, Notes, "Clear Clip";
    EditTool, Notes, "Edit Tool", plain(Key::Num1);
    DrawTool, Notes, "Draw Tool", plain(Key::Num2);
    EraseTool, Notes, "Erase Tool", plain(Key::Num3);
    OctaveDown, Computer, "Octave Down", plain(Key::Z);
    OctaveUp, Computer, "Octave Up", plain(Key::X);
}

pub(crate) fn is_full_screen(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
}

impl CommandId {
    /// Unlike editor-focus routing, this applies to every invocation surface.
    pub(super) fn requires_track(self) -> bool {
        is_track_command(self)
            || matches!(
                self,
                DuplicateTrack
                    | Rename
                    | CreateClip
                    | MuteTrack
                    | SoloTrack
                    | ArmTrack
                    | ImportAudio
                    | InstrumentParameters
                    | Freeze
                    | Bounce
                    | BounceInPlace
            )
    }

    pub(crate) fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::AudioSettings => &["audio setup"],
            Self::InputSettings => &["mic", "microphone", "input"],
            Self::SampleBrowser => &["library", "samples"],
            Self::SetTempo => &["bpm", "tempo"],
            Self::CreateSubmix => &["group channels", "mixer", "routing", "bus"],
            Self::GoToBar => &["jump", "go to", "position", "seek", "locate"],
            Self::ShareMp3 => &["mp3", "share mp3"],
            Self::ExportAudio => &["render", "wav", "mixdown"],
            Self::ExportStems => &["separate tracks"],
            Self::DrumTrack => &["drums"],
            Self::AddAudioTrack => &["vocal track", "audio track", "record audio"],
            Self::ArmFollows => &["auto arm", "record arm"],
            Self::OpenPiano => &["piano"],
            Self::ShowDevices => &["effects", "fx"],
            Self::Reliability => &["takes", "gaps", "plug-in cpu", "dropouts"],
            Self::AddVca => &["vca", "fader group", "dca"],
            Self::Appearance => &["theme", "color", "accent", "dark mode"],
            Self::FullScreen => &["fullscreen", "window", "maximize"],
            Self::Mixer => &["snapshot", "mix a/b"],
            Self::DevicesUnderEditor => &["device strip", "split devices", "instrument"],
            _ => &[],
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            OpenProject => "Open Project…",
            OpenDemo => "Open Demo",
            Save => "Save",
            CollectMedia => "Collect All Media & Save…",
            ImportMidi => "Import MIDI…",
            ImportAudio => "Import Audio…",
            #[cfg(feature = "youtube")]
            ImportYouTube => "Import YouTube Audio…",
            AudioSettings => "Audio & MIDI Settings…",
            ExportMidi => "Export MIDI…",
            ExportAudio => "Export Audio…",
            ExportStems => "Export Stems…",
            ReleaseNotes => "Release All Notes",
            Inspector => "Track Inspector",
            KeyboardPanel => "Keyboard Panel",
            Shortcuts => "Keyboard Shortcuts",
            TranscribeClip => "Transcribe Melodic to MIDI",
            TranscribeDrums => "Transcribe Drums to MIDI",
            ReverseAudio => "Reverse",
            NormalizeAudio => "Normalize",
            Delete => "Delete",
            Rename => "Rename Clip",
            Split => "Split at Playhead",
            SampleBrowser => "Browser",
            Metronome => "Metronome",
            ToggleLoop => "Loop",
            TogglePunch => "Auto Punch",
            MidiLearn => "MIDI Learn",
            Mixer => "Mixer",
            Arrangement => "Arrangement",
            WorkspaceArrange => "Tracking",
            WorkspaceEdit => "Editing",
            WorkspaceMix => "Mixing",
            WorkspaceFocus => "Focus",
            _ => self.spec().label,
        }
    }

    pub fn shortcut(self, ctx: &egui::Context) -> String {
        crate::shortcuts::Keymap::get(ctx)
            .keys(self)
            .first()
            .map(|k| crate::shortcuts::display(ctx, k))
            .unwrap_or_default()
    }

    pub fn hint(self, ctx: &egui::Context, label: &str) -> String {
        let key = self.shortcut(ctx);
        if key.is_empty() {
            label.to_owned()
        } else {
            format!("{label} ({key})")
        }
    }

    pub fn consume(self, ctx: &egui::Context) -> bool {
        let map = crate::shortcuts::Keymap::get(ctx);
        ctx.input_mut(|input| map.consume(self, input))
    }

    pub fn pressed(self, ui: &egui::Ui) -> bool {
        let map = crate::shortcuts::Keymap::get(ui.ctx());
        ui.input(|input| {
            input.events.iter().any(|event| {
                matches!(event,
                    egui::Event::Key { key, modifiers, pressed: true, repeat: false, .. }
                    if map.matches(self,*key, *modifiers)
                )
            })
        })
    }

    pub fn button(self, ctx: &egui::Context) -> egui::Button<'static> {
        egui::Button::new(self.menu_label()).shortcut_text(self.shortcut(ctx))
    }
}

impl DawApp {
    pub(crate) fn command_enabled(&self, id: CommandId, ctx: &egui::Context) -> bool {
        let track = || self.active_track_id().and_then(|id| self.project.track(id));
        let room = self.project.tracks.len() < daw_core::MAX_TRACKS;
        match id {
            _ if self.master_selected() && id.requires_track() => false,
            Capture => {
                self.recording.session.is_none()
                    && !self.recording.is_finalizing()
                    && self.retro.has_notes()
                    && (!self.master_selected()
                        || self.retro.has_routed_notes()
                        || self.capture_fallback().is_some())
            }
            ToggleReference | ClearReference => self.reference_ready(),
            ClearSolo => self.project.tracks.iter().any(|t| t.solo && !t.is_return()),
            Undo => self.edits.can_undo(),
            Redo => self.edits.can_redo(),
            ClearRecent => !self.doc.recent.is_empty(),
            ActualSize => (ctx.zoom_factor() - 1.0).abs() > 0.001,
            SetTempo => !self.recording.timing_locked(),
            RepeatToLoopEnd
                if self.recording.session.is_some() || self.recording.is_finalizing() =>
            {
                false
            }
            GoToBar => !self.recording.timing_locked(),
            TogglePunch | PunchInPlayhead | PunchOutPlayhead => !self.recording.timing_locked(),
            PunchSelection => {
                !self.recording.timing_locked() && self.punch_selection_span().is_some()
            }
            DrumTrack => !self.edits.dragging() && !self.is_recording() && room,
            ScanPlugins => self.clap.scan_rx.is_none(),
            AddTrack | AddAudioTrack => room && !self.edits.dragging(),
            MuteTrack => track().is_some() && !self.edits.dragging(),
            SoloTrack => {
                !self.edits.dragging() && track().is_some_and(|t| !t.is_return() && !t.is_vca())
            }
            ArmTrack => {
                !self.edits.dragging()
                    && !self.recording.timing_locked()
                    && track().is_some_and(Track::accepts_clips)
            }
            GroupBus => {
                room && !self.edits.dragging() && self.project.group_count() < daw_core::MAX_GROUPS
            }
            AddVca => {
                room && !self.edits.dragging() && self.project.vca_count() < daw_core::MAX_VCAS
            }
            DuplicateTrack => {
                room && !self.edits.dragging()
                    && track().is_some_and(|t| {
                        (!t.is_return() || self.project.return_count() < daw_core::MAX_RETURNS)
                            && (!t.is_group() || self.project.group_count() < daw_core::MAX_GROUPS)
                            && (!t.is_vca() || self.project.vca_count() < daw_core::MAX_VCAS)
                    })
            }
            ReverbReturn | DelayReturn => {
                room && self.project.return_count() < daw_core::MAX_RETURNS
            }
            MasterReverb | MasterDelay => {
                self.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS
            }
            InstrumentParameters => {
                track().is_some_and(|t| t.clap_instrument.is_some() && !t.is_frozen())
            }
            EffectParameters if self.master_selected() => {
                !self.project.master_effects.is_empty()
                    && self
                        .clap
                        .mounted
                        .contains_key(&(daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(0)))
            }
            EffectParameters => {
                track().is_some_and(|t| !t.clap_effects.is_empty() && !t.is_frozen())
            }
            NewPattern => self.can_add_pattern(),
            ConvertPattern => {
                self.recording.session.is_none()
                    && !self.edits.dragging()
                    && self.pattern_target().is_some_and(|(tid, _)| {
                        self.project.track(tid).is_some_and(|t| t.accepts_clips())
                    })
            }
            CreateClip => track().is_some_and(|t| t.accepts_clips() && !t.is_frozen()),
            VolumeAutomation => self.master_selected() || track().is_some_and(|t| !t.is_frozen()),
            DeleteTrack
                if self
                    .selected_track_id
                    .is_some_and(|id| self.recording.protects_track(id)) =>
            {
                false
            }
            Freeze | Bounce | BounceInPlace => track().is_some_and(|t| {
                !t.is_group()
                    && !t.is_return()
                    && if t.is_frozen() {
                        id == Freeze
                    } else {
                        (id != Bounce || room) && (!t.clips.is_empty() || !t.audio_clips.is_empty())
                    }
            }),
            SplitIntoStems | ExtractGuitar | SliceToDrumRack | ConsolidateClip | StripSilence
            | RecordingTempo | TranscribeClip | TranscribeDrums => {
                (id != ExtractGuitar || cfg!(feature = "onnx"))
                    && !self.audio_to_midi.is_running()
                    && self.recording.session.is_none()
                    && !self.edits.dragging()
                    && !self.recording.is_finalizing()
                    && self.clip_process.is_none()
                    && matches!((self.selected_track_id, self.selected_clip),
                        (Some(t), Some(SelectedClip::Audio(c))) if self.project.audio_clip(t,c).is_some()
                        && self.project.track(t).is_some_and(|track| !track.is_frozen()))
            }
            SliceSampler => {
                !self.recording.timing_locked()
                    && track().is_some_and(|t| !t.is_frozen())
                    && matches!(self.selected_clip, Some(SelectedClip::Audio(_)))
            }
            OctaveDown => self.keys.base_octave > 1,
            OctaveUp => self.keys.base_octave < 7,
            PreviousMarker | NextMarker => {
                self.recording.session.is_none()
                    && self
                        .project
                        .adjacent_marker(self.transport.playhead_tick, id == NextMarker)
                        .is_some()
            }
            AddMarker => true,
            // Track commands act on the selected track, not on whichever
            // editor has focus: keep them available (and routed to the
            // arrangement) while the piano roll or step editor is focused.
            _ if (is_track_command(id) || is_clip_command(id))
                && !self.edits.dragging()
                && (self.bottom_tab == BottomTab::Mixer
                    || self.timeline_visible(crate::modal_focus::compact(ctx))) =>
            {
                self.timeline.command_enabled(
                    id,
                    ctx,
                    &self.project,
                    self.selected_track_id,
                    self.selected_clip,
                    self.transport.playhead_tick,
                )
            }
            // The loop button is locked while recording; so is its key.
            MakeVariation => self.can_make_variation(),
            LoopPattern => self.can_loop_pattern(),
            ToggleLoop => !self.recording.timing_locked(),
            _ => match id.spec().group {
                Group::General | Group::Computer => true,
                _ if self.bottom_tab == BottomTab::Mixer || self.edits.dragging() => false,
                Group::Notes | Group::Editing
                    if (self.focus.editor == EditorFocus::PianoRoll || id == Quantize)
                        && self.bottom_tab == BottomTab::PianoRoll =>
                {
                    let (Some(t), Some(SelectedClip::Midi(c))) =
                        (self.selected_track_id, self.selected_clip)
                    else {
                        return false;
                    };
                    self.project
                        .track(t)
                        .is_some_and(|track| track.accepts_clips())
                        && self.project.clip(t, c).is_some_and(|clip| {
                            clip.pattern.is_none()
                                && self
                                    .piano_roll
                                    .command_enabled(id, ctx, !clip.notes.is_empty())
                        })
                }
                Group::Arrangement | Group::Editing
                    if self.focus.editor == EditorFocus::Timeline
                        && self.timeline_visible(crate::modal_focus::compact(ctx)) =>
                {
                    self.timeline.command_enabled(
                        id,
                        ctx,
                        &self.project,
                        self.selected_track_id,
                        self.selected_clip,
                        self.transport.playhead_tick,
                    )
                }
                _ => false,
            },
        }
    }

    pub(crate) fn run_command(&mut self, id: CommandId, ctx: &egui::Context, time: f64) {
        if !self.command_enabled(id, ctx) {
            return;
        }
        if matches!(
            id,
            OpenPiano
                | ShowDevices
                | ToggleDevices
                | DevicesUnderEditor
                | EditClip
                | CreateClip
                | NewPattern
                | DrumTrack
                | Arrangement
        ) {
            self.layout.panes = Default::default();
        }
        if self.desk.open {
            self.route_desk_command(id);
        }
        let track = self.active_track_id();
        match id {
            FindCommand => self.palette.open(),
            GoToBar => self.go_to_bar = Some(Default::default()),
            // Goes through the same unsaved-changes guard as closing the window.
            Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            NewProject => self.request_project_action(ProjectAction::New, time),
            ClearRecent => self.doc.recent.clear(),
            SaveAs => {
                self.files.picker = Some(FilePicker::SaveProject {
                    before_action: false,
                })
            }
            MissingMedia => self.files.show_missing_media = true,
            Overview => self.transport.show_overview = !self.transport.show_overview,
            ClockTime => self.transport.show_clock = !self.transport.show_clock,
            Tips => {
                self.layout.tips_dismissed = !self.layout.tips_dismissed;
                self.save_settings();
            }
            ReduceMotion => {
                self.layout.reduce_motion = !self.layout.reduce_motion;
                theme::set_reduced_motion(ctx, self.layout.reduce_motion);
                self.save_settings();
            }
            ZoomIn => egui::gui_zoom::zoom_in(ctx),
            ZoomOut => egui::gui_zoom::zoom_out(ctx),
            ActualSize => ctx.set_zoom_factor(1.0),
            FullScreen => {
                let on = is_full_screen(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!on));
            }
            OctaveUp => self.keys.base_octave += 1,
            OctaveDown => self.keys.base_octave -= 1,
            PreviousMarker | NextMarker => {
                if let Some(tick) = self
                    .project
                    .adjacent_marker(self.transport.playhead_tick, id == NextMarker)
                {
                    let tx = self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx);
                    self.transport
                        .issue_seek_tick(tick.tick, &mut self.project.transport, tx);
                }
            }
            // These actions run during the owning editor's normal frame transaction.
            RenameTrack
            | DeleteTrack
            | SaveTrackTemplate
            | MoveTrackUp
            | MoveTrackDown
            | HideAutomation
            | TransposeSelectedDown
            | TransposeSelectedUp
            | TransposeClipDown
            | TransposeClipUp
            | Rename
            | EditClip
            | RepeatToLoopEnd
            | LoopSelection
            | Split
            | Join
            | DuplicateLinked
            | LinkClips
            | MakeIndependent
            | MuteClip
            | InsertSilence
            | DeleteTime
            | DuplicateTime
            | LoopClip
            | ExpandTakes
            | FlattenTake
            | FollowTempo
            | ReverseAudio
            | NormalizeAudio
            | PitchUpOctave
            | PitchUp
            | PitchDown
            | PitchDownOctave
            | Stretch50
            | Stretch75
            | Stretch150
            | Stretch200
            | SelectAll
            | Copy
            | Cut
            | Paste
            | Duplicate
            | Delete
            | Quantize
            | Chop
            | Legato
            | Humanize
            | StrumDown
            | StrumUp
            | DoubleSpeed
            | HalfSpeed
            | ReverseNotes
            | Invert
            | ClearClip
            | EditTool
            | DrawTool
            | EraseTool => {
                let owner = if id == Quantize {
                    EditorFocus::PianoRoll
                } else if is_track_command(id) || is_clip_command(id) {
                    if !self.timeline_visible(crate::modal_focus::compact(ctx)) {
                        self.reveal_timeline();
                    }
                    EditorFocus::Timeline
                } else {
                    self.focus.editor
                };
                self.palette.edit = Some((owner, id));
            }
            Play => self.toggle_play_or_finish_recording(time),
            Stop => {
                self.finish_recording_as_edit(time);
                self.transport.stop_and_rewind(
                    &mut self.project.transport,
                    self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
                );
            }
            Record => {
                if self.recording.session.is_some() {
                    self.finish_recording_as_edit(time);
                } else {
                    self.start_recording(time);
                }
            }
            Capture => self.capture_retrospective_midi(time),
            IdeaHistory => self.toggle_ideas(),
            ReleaseNotes => self.panic_all_notes(),
            ScanPlugins => {
                if self.clap.scan_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.clap.scan_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::plugin_worker::scan());
                    });
                    self.set_status("Scanning plug-ins…", false, time);
                }
            }
            Metronome => {
                self.metronome.enabled = !self.metronome.enabled;
                self.send_metronome_params();
            }
            TogglePunch | PunchSelection | PunchInPlayhead | PunchOutPlayhead => {
                self.run_punch_command(id, time);
            }
            MakeVariation => self.make_variation(time),
            LoopPattern => self.loop_pattern(ctx, time),
            ToggleLoop => {
                let enabled = !self.project.transport.loop_region.enabled;
                self.edit(edit::Sync::NONE, |app| {
                    app.project.transport.loop_region.enabled = enabled;
                });
                self.send_command(daw_core::Command::SetLoopEnabled(enabled));
            }
            MasterReverb | MasterDelay => {
                let reverb = id == MasterReverb;
                let (plugin_id, name) = if reverb {
                    (daw_core::BUILTIN_REVERB_ID, "OverDAW Reverb")
                } else {
                    (daw_core::BUILTIN_DELAY_ID, "OverDAW Delay")
                };
                if self.project.master_effects.len() < daw_core::MAX_TRACK_EFFECTS {
                    self.edit(crate::edit::Sync::PLUGINS, |app| {
                        app.project.master_effects.push(daw_core::ClapPluginConfig {
                            bundle_path: daw_core::BUILTIN_CLAP_BUNDLE.to_owned(),
                            plugin_id: plugin_id.to_owned(),
                            plugin_name: name.to_owned(),
                            ..Default::default()
                        });
                    });
                    self.set_status(format!("Added {name} to the master bus"), false, time);
                } else {
                    self.set_status("The master rack is full", true, time);
                }
            }
            ReverbReturn | DelayReturn => {
                let before = self.project.clone();
                self.add_return(id == DelayReturn, time);
                self.commit_edit(&before, crate::edit::Sync::NONE);
            }
            AddTrack => self.edit(edit::Sync::NONE, |app| {
                let (tid, cmd) = append_track(&mut app.project);
                app.send_command(cmd);
                app.selected_track_id = Some(tid);
                app.selected_clip = None;
            }),
            AddAudioTrack => self.edit(edit::Sync::NONE, |app| {
                let (tid, cmd) = append_track(&mut app.project);
                let source = recording::audio_source(app.recording.input_channel_map);
                let number = 1 + app
                    .project
                    .tracks
                    .iter()
                    .filter(|t| recording::audio_map(t.input_source).is_some())
                    .count();
                if let Some(track) = app.project.track_mut(tid) {
                    track.name = format!("Audio {number}");
                    track.input_source = source;
                }
                app.send_command(cmd);
                app.selected_track_id = Some(tid);
                app.selected_clip = None;
            }),
            MuteTrack | SoloTrack => {
                if let Some(tid) = track {
                    self.edit(edit::Sync::NONE, |app| {
                        let commands = if id == MuteTrack {
                            click_mute(&mut app.project, tid, false)
                        } else {
                            click_solo(&mut app.project, tid, false)
                        };
                        for command in commands {
                            app.send_command(command);
                        }
                    });
                }
            }
            ArmTrack => {
                if let Some(tid) = track {
                    self.edit(edit::Sync::NONE, |app| {
                        let armed = app.project.track(tid).is_some_and(|t| t.armed);
                        recording::set_track_armed(&mut app.project, tid, !armed);
                    });
                    self.sync_armed_track();
                }
            }
            ArmFollows => {
                self.recording.arm_follows = !self.recording.arm_follows;
                self.save_settings();
            }
            DuplicateTrack => {
                if let Some(tid) = track {
                    self.edit(edit::Sync::NONE, |app| app.duplicate_track(tid, time));
                }
            }
            AddMarker => self.edit(edit::Sync::NONE, |app| {
                app.project.add_marker(app.transport.playhead_tick);
            }),
            GroupBus => self.edit(edit::Sync::NONE, |app| app.add_group(time)),
            AddVca => self.edit(edit::Sync::NONE, |app| app.add_vca(time)),
            CreateSubmix => self.open_submix(),
            NewPattern => self.new_pattern(),
            ConvertPattern => {
                if let Some((t, c)) = self.pattern_target() {
                    self.edit(edit::Sync::NONE, |app| {
                        app.project.clip_mut(t, c).unwrap().pattern = None;
                        app.bottom_tab = BottomTab::PianoRoll;
                        app.focus.editor = EditorFocus::PianoRoll;
                    });
                }
            }
            CreateClip => {
                if let Some(tid) = track {
                    self.edit(edit::Sync::SEQUENCE, |app| {
                        let start = app
                            .project
                            .signature_map()
                            .floor(app.transport.playhead_tick, app.timeline.snap);
                        let length = app.project.new_clip_length(
                            start,
                            app.project
                                .signature_map()
                                .shift_bars(start, 2)
                                .saturating_sub(start),
                        );
                        if let Some(clip) = app.project.add_clip(tid, "MIDI clip", start, length) {
                            app.selected_track_id = Some(tid);
                            app.selected_clip = Some(SelectedClip::Midi(clip));
                            app.bottom_tab = BottomTab::PianoRoll;
                            app.focus.editor = EditorFocus::PianoRoll;
                        }
                    });
                }
            }
            VolumeAutomation if self.master_selected() => self.edit(edit::Sync::SEQUENCE, |app| {
                let lane = &mut app.project.master_volume_automation;
                lane.enabled = !lane.enabled;
                if lane.enabled {
                    app.timeline.show_master_automation = true;
                    let lanes = &mut app.timeline.master_auto_lanes;
                    if !lanes.contains(&timeline::AutoParam::Volume) {
                        lanes.push(timeline::AutoParam::Volume);
                    }
                }
            }),
            VolumeAutomation => self.edit(edit::Sync::TRACKS, |app| {
                if let Some(track) = app.active_track_mut() {
                    track.volume_automation.enabled = !track.volume_automation.enabled;
                    if track.volume_automation.enabled {
                        let tid = track.id;
                        let lanes = app.timeline.automation_lanes.entry(tid).or_default();
                        if !lanes.contains(&timeline::AutoParam::Volume) {
                            lanes.push(timeline::AutoParam::Volume);
                        }
                    }
                }
            }),
            EffectParameters if self.master_selected() => {
                self.clap.editor_slot = Some((daw_core::MASTER_BUS_ID, ClapPluginRole::Effect(0)));
            }
            InstrumentParameters | EffectParameters => {
                if let Some(track_id) = track {
                    self.clap.editor_slot = Some((
                        track_id,
                        if id == InstrumentParameters {
                            ClapPluginRole::Instrument
                        } else {
                            ClapPluginRole::Effect(0)
                        },
                    ));
                }
            }
            GhostNotes => self.piano_roll.show_ghosts = !self.piano_roll.show_ghosts,
            OpenProject => self.files.picker = Some(FilePicker::OpenProject),
            Save => self.save_project_or_pick(false, time),
            OpenDemo => self.request_project_action(ProjectAction::Demo, time),
            StartScreen => self.layout.show_start = true,
            ImportAudio => self.files.picker = Some(FilePicker::ImportAudio),
            #[cfg(feature = "youtube")]
            ImportYouTube => self.youtube_import.show(),
            ImportMidi => self.files.picker = Some(FilePicker::ImportMidi),
            ExportMidi => self.files.picker = Some(FilePicker::ExportMidi),
            ExportAudio | ExportStems => {
                use crate::project_files::{ExportMode, ExportState};
                let mode = if id == ExportAudio {
                    ExportMode::MasterMix
                } else {
                    ExportMode::Stems
                };
                let export = &mut self.files.export;
                if !export.is_running() && export.mode != mode {
                    export.destination = None;
                    export.state = ExportState::Idle;
                    export.mode = mode;
                }
                export.open = true;
            }
            ClearSolo => self.edit(crate::edit::Sync::NONE, |app| {
                let mut ids = Vec::new();
                for t in app
                    .project
                    .tracks
                    .iter_mut()
                    .filter(|t| t.solo && !t.is_return())
                {
                    t.solo = false;
                    ids.push(t.id);
                }
                for track_id in ids {
                    app.send_command(daw_core::Command::SetTrackSolo {
                        track_id,
                        solo: false,
                    });
                }
            }),
            Undo => {
                self.perform_undo(time);
            }
            Redo => {
                self.perform_redo(time);
            }
            Mixer => self.bottom_tab = BottomTab::Mixer,
            Arrangement => {
                if self.bottom_tab == BottomTab::Mixer {
                    self.bottom_tab = self.last_pane_tab;
                }
            }
            ChooseReference => self.choose_reference(),
            ToggleReference => self.toggle_reference(),
            ClearReference => self.clear_reference(),
            SoundField => self.open_live_view(live_views::View::Field),
            CueDesk => self.open_live_view(live_views::View::Desk),
            Reliability => self.reliability.open = true,
            InputSettings => self.open_input_settings(),
            SetTempo => self.transport.focus_tempo = true,
            OpenPiano => {
                self.bottom_tab = BottomTab::PianoRoll;
                self.focus.editor = EditorFocus::PianoRoll;
            }
            ShowDevices => self.bottom_tab = BottomTab::Devices,
            DrumTrack => self.new_drum_track(),
            ShareMp3 => {
                self.files
                    .export
                    .choose_preset(crate::project_files::ExportPreset::Mp3);
                self.files.export.open = true;
            }
            AudioSettings => self.layout.show_audio_settings = true,
            Shortcuts => self.layout.show_shortcuts = !self.layout.show_shortcuts,
            Guide => self.layout.show_guide = !self.layout.show_guide,
            Appearance => self.layout.show_appearance = !self.layout.show_appearance,
            SampleBrowser => {
                let open = !self.samples.open;
                self.set_sample_browser_open(open);
            }
            CollectMedia => self.collect_all_media(time),
            AudioToMidi => {
                self.audio_to_midi.open = true;
            }
            Freeze | Bounce | BounceInPlace => {
                use crate::track_render::{TrackRenderAction, TrackRenderMode};
                if let Some(tid) = track {
                    if self.project.track(tid).is_some_and(Track::is_frozen) {
                        self.edit(edit::Sync::NONE, |app| {
                            app.request_track_render(TrackRenderAction::Unfreeze(tid), time);
                        });
                    } else {
                        let mode = if id == Freeze {
                            TrackRenderMode::Freeze
                        } else if id == BounceInPlace {
                            TrackRenderMode::BounceInPlace
                        } else {
                            TrackRenderMode::Bounce
                        };
                        self.request_track_render(TrackRenderAction::Render(tid, mode), time);
                    }
                }
            }
            ToggleDevices => {
                // With Devices under the clip editor, Shift+Tab moves the
                // keyboard between the two instead of swapping the pane.
                if !self.toggle_devices_strip_focus(ctx) {
                    self.bottom_tab = match self.bottom_tab {
                        BottomTab::Devices => BottomTab::PianoRoll,
                        _ => BottomTab::Devices,
                    };
                }
            }
            DevicesUnderEditor => self.set_devices_under(!self.layout.devices_under),
            Inspector => {
                let panel = self.inspector_open_mut(modal_focus::compact(ctx));
                *panel = !*panel;
            }
            TempoLane => {
                self.timeline.tempo_lane.visible = !self.timeline.tempo_lane.visible;
            }
            Tuner => {
                self.tuner.enabled = !self.tuner.enabled;
            }
            MidiLearn => {
                self.midi_learn.mode = !self.midi_learn.mode;
                if !self.midi_learn.mode {
                    self.midi_learn.target = None;
                    self.set_status("MIDI Learn off", false, time);
                } else {
                    self.set_status("MIDI Learn on — click a highlighted control, then move a knob or key (Esc to exit)", false, time);
                }
            }
            KeyboardPanel => {
                self.layout.show_keyboard_panel = !self.layout.show_keyboard_panel;
            }
            WorkspaceArrange | WorkspaceEdit | WorkspaceMix | WorkspaceFocus => {
                let preset = match id {
                    WorkspaceArrange => crate::workspace_layout::WorkspacePreset::Arrange,
                    WorkspaceEdit => crate::workspace_layout::WorkspacePreset::Edit,
                    WorkspaceMix => crate::workspace_layout::WorkspacePreset::Mix,
                    _ => crate::workspace_layout::WorkspacePreset::Focus,
                };
                let content_height = ctx.input(|i| i.content_rect().height());
                self.apply_workspace_preset(preset, content_height, time);
            }
            SplitIntoStems | ExtractGuitar | SliceToDrumRack => self.start_clip_tracks(id, time),
            ConsolidateClip => self.consolidate_clip(time),
            StripSilence => self.open_strip_silence(time),
            RecordingTempo => self.open_recording_tempo(time),
            TranscribeClip | TranscribeDrums => {
                use daw_transcribe::StemKind;
                self.transcribe_clip(
                    if id == TranscribeDrums {
                        StemKind::Drums
                    } else {
                        StemKind::Piano
                    },
                    time,
                );
            }
            SliceSampler => {
                if let (Some(tid), Some(SelectedClip::Audio(ac_id))) =
                    (self.selected_track_id, self.selected_clip)
                {
                    self.slice_clip_to_sampler(tid, ac_id, time);
                } else {
                    self.set_status("Select an audio clip first", true, time);
                }
            }
        }
        if matches!(id, Undo | Redo | NewProject | OpenDemo) {
            self.edits.rebase_frame(&self.project);
        }
    }
}

/// Commands that act on the selected track whichever editor has focus.
fn is_clip_command(id: CommandId) -> bool {
    matches!(
        id,
        ReverseAudio
            | NormalizeAudio
            | LoopClip
            | MuteClip
            | RepeatToLoopEnd
            | Split
            | Join
            | DuplicateLinked
            | LinkClips
            | MakeIndependent
    )
}
fn is_track_command(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::RenameTrack
            | CommandId::DeleteTrack
            | CommandId::SaveTrackTemplate
            | CommandId::MoveTrackUp
            | CommandId::MoveTrackDown
            | CommandId::HideAutomation
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_unique_labels_and_unambiguous_bindings() {
        let mut labels = std::collections::HashSet::new();
        let mut bindings = Vec::new();
        for &id in CommandId::ALL {
            let spec = id.spec();
            assert!(labels.insert(spec.label.to_lowercase()), "{id:?}");
            for key in spec.keys {
                for &(other, previous) in &bindings {
                    assert!(key != previous, "{other:?} and {id:?} share a key");
                }
                bindings.push((id, key));
            }
        }
        let map = crate::shortcuts::Keymap::default();
        assert!(map.matches(Redo, Key::Y, Modifiers::COMMAND));
        assert!(map.matches(Redo, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT));
        assert!(!map.matches(Undo, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT));
        assert!(!map.matches(AddMarker, Key::M, Modifiers::COMMAND));
    }

    #[test]
    fn export_commands_reset_incompatible_paths_and_preserve_running_jobs() {
        use crate::project_files::{ExportMode, ExportState};
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.files.export.destination = Some("mix.wav".into());
        app.run_command(ExportStems, &ctx, 0.);
        assert!(app.files.export.open);
        assert_eq!(app.files.export.mode, ExportMode::Stems);
        assert!(app.files.export.destination.is_none());
        let (_worker, job) = std::sync::mpsc::channel();
        app.files.export.destination = Some("stems".into());
        app.files.export.state = ExportState::Rendering(job);
        app.run_command(ExportAudio, &ctx, 0.);
        assert!(app.files.export.is_running());
        assert_eq!(app.files.export.mode, ExportMode::Stems);
        assert_eq!(app.files.export.destination, Some("stems".into()));
    }

    #[test]
    fn shortcuts_follow_the_platform() {
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Windows);
        assert_eq!(MidiLearn.shortcut(&ctx), "Ctrl+M");
        ctx.set_os(egui::os::OperatingSystem::Mac);
        assert_eq!(MidiLearn.shortcut(&ctx), "Cmd+M");
    }
}

#[test]
fn clear_all_solos_is_one_edit_preserving_mutes() {
    let mut app = DawApp::new();
    app.project = crate::demo::Starter::Song.project();
    for t in app.project.tracks.iter_mut().take(2) {
        t.solo = true;
    }
    app.project.tracks[0].muted = true;
    app.run_command(ClearSolo, &egui::Context::default(), 0.);
    assert!(app.project.tracks.iter().all(|t| !t.solo));
    assert!(app.project.tracks[0].muted);
    app.perform_undo(1.);
    assert_eq!(app.project.tracks.iter().filter(|t| t.solo).count(), 2);
}
