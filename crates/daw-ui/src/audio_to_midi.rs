use crate::theme::PickerExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use daw_core::ClapPluginConfig;
use daw_transcribe::StemKind as MidiStemKind;
use daw_transcribe::{
    AudioSource, ImportOptions, ImportResult, InstrumentChoice, InstrumentRole, PipelineConfig,
    PipelineProgress, SeparatorBackend, TranscriptionConfig, TranscriptionMode,
    apply_import_result_with_options,
};
use eframe::egui;

use crate::project_files::FilePicker;
use crate::{DawApp, first_selected_clip};

use daw_transcribe::beatbox::Voice;
use daw_transcribe::worker::{Quality, spawn_pipeline_with_quality};
mod clip_tracks;
mod correction;

struct AudioToMidiJob {
    progress: Receiver<PipelineProgress>,
    cancel: Arc<AtomicBool>,
    cancel_requested: bool,
    project_generation: u64,
    /// Scratch space for staged stem WAVs / sampled kits. Dropping it
    /// deletes everything the analysis wrote (cancel, error, discard).
    staging: Option<tempfile::TempDir>,
}

struct PendingReview {
    result: ImportResult,
    choices: Vec<InstrumentChoice>,
    enabled: Vec<bool>,
    /// The job's staging space; the review's audio paths point into it.
    /// Committing copies only the selected media into the project and
    /// then drops this (deleting the rest); closing the review drops it.
    _staging: Option<tempfile::TempDir>,
}

pub(crate) struct AudioToMidiPanel {
    pub open: bool,
    url: String,
    file_path: Option<PathBuf>,
    backend_api: bool,
    api_endpoint: String,
    stem_drums: bool,
    stem_bass: bool,
    stem_guitar: bool,
    stem_piano: bool,
    stem_other: bool,
    stem_vocals: bool,
    quality: Quality,
    onset_threshold: f32,
    frame_threshold: f32,
    min_note_secs: f32,
    quantize_strength: f32,
    /// Per-instrument quantize (drums strict, pitched gentle, vocals light).
    quantize_per_instrument: bool,
    align_to_beat: bool,
    adopt_bpm: bool,
    match_mix_levels: bool,
    replace_existing: bool,
    replace_initialized: bool,
    clip_tracks: Option<clip_tracks::Job>,
    job: Option<AudioToMidiJob>,
    review: Option<PendingReview>,
    correction: Option<correction::Editor>,
    clip: Option<correction::ClipTarget>,
    error: Option<String>,
    stage: String,
    progress_fraction: f32,
    /// Batch 2/3: transcription engine, cleanup, GM SoundFont and A/B stems.
    mode: TranscriptionMode,
    /// The user's own beatbox sounds, once learned.
    voice: Option<Voice>,
    /// The next beatbox recording opens with examples to learn.
    teach: bool,
    prune_out_of_key_bleed: bool,
    follow_tempo_drift: bool,
    include_muted_audio_stems: bool,
    /// Stage separated stem audio so the review can offer original-audio
    /// tracks and a song-sampled drum kit. Off = MIDI/GM only, no WAVs.
    keep_stem_audio: bool,
    soundfont_path: Option<PathBuf>,
    sf_download_rx: Option<Receiver<std::result::Result<PathBuf, String>>>,
    sf_download_progress: Arc<std::sync::atomic::AtomicU32>,
    sf_download_cancel: Option<Arc<AtomicBool>>,
}

/// Room for this window's longest setting name, so its sliders line up.
const LONG_CAPTION: f32 = 100.0;

impl Default for AudioToMidiPanel {
    fn default() -> Self {
        Self {
            open: false,
            url: String::new(),
            file_path: None,
            backend_api: false,
            api_endpoint: String::new(),
            stem_drums: true,
            stem_bass: true,
            stem_guitar: true,
            stem_piano: true,
            stem_other: true,
            stem_vocals: true,
            quality: Quality::Standard,
            onset_threshold: TranscriptionConfig::import_defaults(MidiStemKind::Other)
                .onset_threshold,
            frame_threshold: TranscriptionConfig::import_defaults(MidiStemKind::Other)
                .frame_threshold,
            min_note_secs: 0.05,
            quantize_strength: 0.0,
            quantize_per_instrument: false,
            align_to_beat: true,
            adopt_bpm: true,
            match_mix_levels: true,
            replace_existing: true,
            replace_initialized: false,
            clip_tracks: None,
            job: None,
            review: None,
            correction: None,
            clip: None,
            error: None,
            stage: String::new(),
            progress_fraction: 0.0,
            mode: TranscriptionMode::SingleInstrument(MidiStemKind::Other),
            voice: None,
            teach: true,
            prune_out_of_key_bleed: false,
            follow_tempo_drift: false,
            include_muted_audio_stems: false,
            keep_stem_audio: true,
            soundfont_path: daw_transcribe::find_available_soundfont(),
            sf_download_rx: None,
            sf_download_progress: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            sf_download_cancel: None,
        }
    }
}

impl AudioToMidiPanel {
    fn draw_source_options(&mut self, ui: &mut egui::Ui) {
        let previous = self.mode;
        egui::ComboBox::from_label("Source type")
                            .selected_text(match self.mode {
                                TranscriptionMode::SingleInstrument(_) => "Single instrument",
                                TranscriptionMode::Melody => "Vocals / solo melody",
                                TranscriptionMode::Drums => "Drums",
                                TranscriptionMode::Beatbox(_) => "Beatboxing (experimental)",
                                TranscriptionMode::SixStemHybrid => {
                                    "Full song · separate instruments"
                                }
                                TranscriptionMode::MuScriptorMultiInstrument => {
                                    "MuScriptor · experimental"
                                }
                            })
                            .show_picker(ui, |ui| {
                                let single = match previous {
                                    TranscriptionMode::SingleInstrument(kind) => kind,
                                    _ => MidiStemKind::Other,
                                };
                                ui.selectable_value(&mut self.mode, TranscriptionMode::SingleInstrument(single), "Single instrument");
                                ui.selectable_value(&mut self.mode, TranscriptionMode::Melody, "Vocals / solo melody");
                                ui.selectable_value(&mut self.mode, TranscriptionMode::Drums, "Drums");
                                // Any beatbox mode keeps the row lit, whichever voice it holds.
                                let beatbox = matches!(previous, TranscriptionMode::Beatbox(_));
                                if ui.selectable_label(beatbox, "Beatboxing (experimental)").clicked() && !beatbox {
                                    self.voice = saved_voice();
                                    self.teach = self.voice.is_none();
                                    self.mode = TranscriptionMode::Beatbox(self.voice);
                                }
                                ui.selectable_value(
                                    &mut self.mode,
                                    TranscriptionMode::SixStemHybrid,
                                    "Full song · separate instruments",
                                )
                                .on_hover_text(
                                    "Separate a mixed recording into instrument tracks. Use a direct mode for isolated recordings.",
                                );
                                if cfg!(any(
                                    feature = "onnx",
                                    feature = "cuda",
                                    feature = "directml",
                                    feature = "coreml",
                                    feature = "rocm",
                                    feature = "migraphx"
                                )) {
                                    ui.selectable_value(
                                        &mut self.mode,
                                        TranscriptionMode::MuScriptorMultiInstrument,
                                        "MuScriptor Multi-Instrument — experimental (up to 35 instruments · CC BY-NC 4.0)",
                                    )
                                    .on_hover_text(
                                        "Kyutai × Mirelo × IRCAM 103M transformer (~412 MB download). Transcribes piano, guitars, bass, strings, brass, reeds, choir, synths & drums directly. Non-commercial weights (CC BY-NC 4.0).",
                                    );
                                } else {
                                    ui.label(
                                        "MuScriptor Multi-Instrument (not included in this version)",
                                    );
                                }
                            });
        ui.add_space(6.0);
        if let TranscriptionMode::SingleInstrument(kind) = &mut self.mode {
            egui::ComboBox::from_label("Instrument")
                .selected_text(kind.label())
                .show_picker(ui, |ui| {
                    for choice in [
                        MidiStemKind::Other,
                        MidiStemKind::Piano,
                        MidiStemKind::Guitar,
                        MidiStemKind::Bass,
                    ] {
                        ui.selectable_value(kind, choice, choice.label());
                    }
                });
        }
        if matches!(self.mode, TranscriptionMode::Beatbox(_)) {
            self.draw_beatbox_options(ui);
            return;
        }
        let mode = self.mode;
        if previous != mode {
            let defaults = TranscriptionConfig::import_defaults(
                mode.direct_kind().unwrap_or(MidiStemKind::Other),
            );
            self.onset_threshold = defaults.onset_threshold;
            self.frame_threshold = defaults.frame_threshold;
        }
        if mode == TranscriptionMode::Melody {
            ui.label("One voice at a time. Use Single instrument for chords.");
        }
        if mode == TranscriptionMode::SixStemHybrid {
            ui.label(egui::RichText::new("Stems to extract (6-stem)").strong());
            ui.horizontal_wrapped(|ui| {
                crate::theme::checkbox(ui, &mut self.stem_drums, "Drums");
                crate::theme::checkbox(ui, &mut self.stem_bass, "Bass");
                crate::theme::checkbox(ui, &mut self.stem_guitar, "Guitar");
                crate::theme::checkbox(ui, &mut self.stem_piano, "Piano");
                crate::theme::checkbox(ui, &mut self.stem_other, "Other / Synth");
                crate::theme::checkbox(ui, &mut self.stem_vocals, "Vocals");
            });
        }
        if mode == TranscriptionMode::MuScriptorMultiInstrument {
            ui.label("MuScriptor analyzes the full mix. Non-commercial use only.");
            return;
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Quality");
            if cfg!(feature = "neural") {
                ui.selectable_value(&mut self.quality, Quality::Fast, "Fast DSP");
            }
            ui.selectable_value(
                &mut self.quality,
                Quality::Standard,
                if cfg!(feature = "neural") {
                    "Neural"
                } else {
                    "Standard"
                },
            );
            ui.selectable_value(&mut self.quality, Quality::CrossCheck, "Cross-check")
                .on_hover_text(
                    if cfg!(feature = "bundled-neural") {
                        "Check attacks, expression and piano sustain. Tracks pitch in voice, guitar and bass."
                    } else if cfg!(feature = "neural") {
                        "Check attacks, expression and piano sustain. Downloads CREPE Tiny for voice, guitar and bass on first use."
                    } else {
                        "Check attacks, expression and piano sustain."
                    },
                );
        });

        ui.add(
            crate::theme::ValueSlider::new(&mut self.onset_threshold, 0.05..=0.95)
                .text("Onset threshold")
                .label_width(LONG_CAPTION),
        );
        if mode != TranscriptionMode::Drums {
            ui.add(
                crate::theme::ValueSlider::new(&mut self.frame_threshold, 0.05..=0.9)
                    .text("Frame threshold")
                    .label_width(LONG_CAPTION),
            );
            let original = f64::from(self.min_note_secs);
            ui.add(
                crate::theme::ValueSlider::new(&mut self.min_note_secs, 0.02..=0.5)
                    .text("Min note length")
                    .label_width(LONG_CAPTION)
                    .custom_formatter(|v, _| {
                        crate::theme::format_unit(v, crate::theme::Unit::Seconds)
                    })
                    .custom_parser(crate::theme::keep_unedited(
                        original,
                        crate::theme::format_unit(original, crate::theme::Unit::Seconds),
                        |text| crate::theme::parse_unit(text, crate::theme::Unit::Seconds),
                    )),
            );
        }
        ui.small("Raise thresholds to reduce extra notes. Lower them to recover quieter notes.");
    }

    fn draw_beatbox_options(&mut self, ui: &mut egui::Ui) {
        if let Some(voice) = self.voice {
            crate::theme::checkbox(
                ui,
                &mut self.teach,
                "This recording starts by teaching my sounds",
            )
            .on_hover_text("Learn them again, for another person or microphone");
            if !self.teach {
                let [kicks, snares, hats] = voice.heard;
                ui.label(format!(
                    "Uses the sounds it learned from you ({kicks} kicks, {snares} snares, \
                     {hats} hi-hats)."
                ));
            }
        }
        if self.teach {
            ui.label("Record this in one go, then choose the file:");
            for step in [
                "1.  Four kicks, then a pause",
                "2.  Four snares, then a pause",
                "3.  Four hi-hats, then a pause",
                "4.  Your beat",
            ] {
                ui.label(step);
            }
            ui.small(
                "Pause for at least a second. OverDAW remembers your sounds, so next time you \
                 can go straight to the beat.",
            );
        }
        self.mode = TranscriptionMode::Beatbox(self.voice.filter(|_| !self.teach));
        ui.add_space(4.0);
        ui.add(
            crate::theme::ValueSlider::new(&mut self.onset_threshold, 0.05..=0.95)
                .text("Onset threshold")
                .label_width(LONG_CAPTION),
        );
        ui.small("Raise it if breaths become hits. Lower it if soft hits go missing.");
    }

    fn enabled_stems(&self) -> Vec<MidiStemKind> {
        if let Some(kind) = self.mode.direct_kind() {
            return vec![kind];
        }
        let mut stems = Vec::new();
        if self.stem_drums {
            stems.push(MidiStemKind::Drums);
        }
        if self.stem_bass {
            stems.push(MidiStemKind::Bass);
        }
        if self.stem_guitar {
            stems.push(MidiStemKind::Guitar);
        }
        if self.stem_piano {
            stems.push(MidiStemKind::Piano);
        }
        if self.stem_other {
            stems.push(MidiStemKind::Other);
        }
        if self.stem_vocals {
            stems.push(MidiStemKind::Vocals);
        }
        stems
    }

    fn has_source(&self) -> bool {
        !self.url.trim().is_empty() || self.file_path.is_some()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.job.is_some() || self.clip_tracks.is_some()
    }

    /// Whether the one-click SoundFont download is in flight (its
    /// progress bar needs the same repaint polling as a running job).
    pub(crate) fn sf_download_active(&self) -> bool {
        self.sf_download_rx.is_some()
    }

    pub(crate) fn abandon(&mut self) {
        self.clip_tracks = None;
        if let Some(job) = self.job.take() {
            retire_job(job);
        }
        if let Some(cancel) = &self.sf_download_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.review = None;
        self.correction = None;
        self.clip = None;
        self.stage.clear();
        self.progress_fraction = 0.0;
        self.error = None;
        self.open = false;
        self.replace_initialized = false;
    }

    /// Opens on the beatbox instructions, for screenshots.
    pub(crate) fn capture_beatbox(&mut self) {
        self.mode = TranscriptionMode::Beatbox(None);
        self.open = true;
    }

    pub(crate) fn set_file_path(&mut self, path: PathBuf) {
        self.file_path = Some(path);
        self.url.clear();
        self.review = None;
        self.correction = None;
        self.clip = None;
        self.error = None;
        self.open = true;
    }

    fn cancel(&mut self) {
        if let Some(job) = &self.clip_tracks {
            job.cancel();
            self.stage = "Cancelling…".into();
        }
        if let Some(job) = &mut self.job {
            job.cancel_requested = true;
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts the one-click GM SoundFont download on a background thread.
    fn start_soundfont_download(&mut self) {
        if self.sf_download_rx.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::clone(&self.sf_download_progress);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_cancel = Arc::clone(&cancel);
        if std::thread::Builder::new()
            .name("overdaw-soundfont-download".to_owned())
            .spawn(move || {
                let result = daw_transcribe::ensure_default_soundfont(&worker_cancel, &|frac| {
                    progress.store(frac.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                })
                .map_err(|err| err.to_string());
                let _ = tx.send(result);
            })
            .is_err()
        {
            self.error = Some("Could not start the SoundFont download thread".to_owned());
            return;
        }
        self.sf_download_rx = Some(rx);
        self.sf_download_cancel = Some(cancel);
        self.sf_download_progress
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
    }
}

/// The beatbox sounds learned in an earlier session.
fn saved_voice() -> Option<Voice> {
    Voice::from_text(&std::fs::read_to_string(voice_path()?).ok()?)
}

fn voice_path() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("beatbox-sounds.txt"))
}

/// Deletes the project-media copies `adopt_import_media` made for an import
/// that was then not committed (nothing references them).
fn remove_adopted_media(result: &ImportResult) {
    for stem in &result.stems {
        if let Some(path) = &stem.audio_stem_path {
            let _ = std::fs::remove_file(path);
        }
        if let Some(kit) = &stem.extracted_drum_kit {
            for path in daw_engine::sample_refs::sample_ref_paths(
                &kit.plugin_config.plugin_id,
                &kit.plugin_config.state_blob,
            ) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Cancels a job that is being abandoned (panel closed, project switched)
/// without deleting its staging folder under the still-running worker:
/// the worker may be mid-write, and deleting first would let it recreate
/// the folder and orphan the files. A small reaper thread drains the
/// progress channel until the worker exits (the channel disconnects when
/// its thread ends) and only then drops — deletes — the staging folder.
fn retire_job(job: AudioToMidiJob) {
    job.cancel.store(true, Ordering::Relaxed);
    let Some(staging) = job.staging else {
        return;
    };
    // Detach the folder from `TempDir` first: if the thread cannot start,
    // the dropped closure must not delete it under the worker.
    let folder = staging.keep();
    let progress = job.progress;
    let spawned = std::thread::Builder::new()
        .name("overdaw-a2m-reaper".to_owned())
        .spawn(move || {
            while progress.recv().is_ok() {}
            let _ = std::fs::remove_dir_all(&folder);
        });
    if let Err(err) = spawned {
        // Could not wait for the worker: keep the folder (leaving temp
        // files behind is safer than deleting under a live writer).
        eprintln!("audio-to-MIDI: could not start cleanup thread ({err}); staging kept");
    }
}

// Stop clears the live session before the audio worker returns. The pending
// batch still needs the original tracks for both its WAVs and its MIDI.
fn import_blocker(
    replace: bool,
    recording: &crate::recording::RecordingState,
) -> Option<&'static str> {
    if !replace {
        None
    } else if recording.is_finalizing() {
        Some("Wait for the recording to finish saving before replacing tracks")
    } else if recording.session.is_some() || !recording.unsaved_takes.is_empty() {
        Some("Finish or discard the current recording before replacing tracks")
    } else {
        None
    }
}

fn is_unmodified_starter_project(app: &DawApp) -> bool {
    app.doc.path.is_none()
        && !app.edits.is_dirty()
        && app.project.tracks.len() == 1
        && app.project.tracks[0].clips.is_empty()
        && app.project.tracks[0].audio_clips.is_empty()
        && matches!(
            app.project.tracks[0].name.as_str(),
            "Track 1" | "Lead Synth"
        )
}

fn choice_label(choice: &InstrumentChoice) -> String {
    match choice {
        InstrumentChoice::GmSoundFont { program, drum_mode } => {
            if *drum_mode {
                format!("GM Drum Kit (program {program})")
            } else {
                let idx = usize::from((*program).min(127));
                format!("GM: {}", daw_plugins::GM_PROGRAM_NAMES[idx])
            }
        }
        InstrumentChoice::SampledDrumKit => "Sampled Kit from Song (Drum Rack)".to_owned(),
        InstrumentChoice::BuiltIn(role) => role.label().to_owned(),
        InstrumentChoice::Clap(cfg) => {
            if cfg.plugin_name.is_empty() {
                cfg.plugin_id.clone()
            } else {
                format!("CLAP: {}", cfg.plugin_name)
            }
        }
        InstrumentChoice::AudioStem => "Keep as Original Audio Stem".to_owned(),
        InstrumentChoice::Skip => "Skip".to_owned(),
    }
}

impl DawApp {
    fn keep_voice(&mut self, voice: Voice, ui_time: f64) {
        self.audio_to_midi.voice = Some(voice);
        self.audio_to_midi.teach = false;
        let saved = voice_path().ok_or_else(|| std::io::Error::other("no data folder"));
        if let Err(err) = saved.and_then(|path| {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(path, voice.to_text())
        }) {
            self.set_status(
                format!("Learned your sounds, but could not save them for next time: {err}"),
                true,
                ui_time,
            );
        }
    }

    fn start_audio_to_midi_import(&mut self, ui_time: f64) {
        let panel = &self.audio_to_midi;
        if panel.is_running() {
            return;
        }
        let enabled_stems = panel.enabled_stems();
        if enabled_stems.is_empty() && panel.mode == TranscriptionMode::SixStemHybrid {
            self.set_status("Choose at least one stem to extract", true, ui_time);
            return;
        }
        let existing_count = if panel.replace_existing {
            0
        } else {
            self.project.tracks.len()
        };
        if panel.mode != TranscriptionMode::MuScriptorMultiInstrument
            && existing_count + enabled_stems.len() > daw_core::MAX_TRACKS
        {
            let free = daw_core::MAX_TRACKS.saturating_sub(existing_count);
            let message = format!(
                "Not enough track slots: {} selected but only {free} free \
                 (the project limit is {})",
                crate::theme::counted(enabled_stems.len(), "stem"),
                daw_core::MAX_TRACKS
            );
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        if panel.mode == TranscriptionMode::SixStemHybrid
            && panel.backend_api
            && panel.api_endpoint.trim().is_empty()
        {
            let message = "Enter the remote stem-separation API endpoint".to_owned();
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        }
        let source = if panel.url.trim().is_empty() {
            match &panel.file_path {
                Some(path) => AudioSource::File(path.clone()),
                None => {
                    let hint = if cfg!(feature = "youtube") {
                        "Choose an audio file or paste a YouTube URL"
                    } else {
                        "Choose an audio file"
                    };
                    self.set_status(hint, true, ui_time);
                    return;
                }
            }
        } else {
            AudioSource::YouTube(panel.url.clone())
        };
        let backend = if panel.mode == TranscriptionMode::SixStemHybrid && panel.backend_api {
            SeparatorBackend::Api {
                endpoint: panel.api_endpoint.clone(),
            }
        } else {
            SeparatorBackend::LocalOnnx
        };
        // Stem audio is only written when the user wants it offered (and
        // only the 6-stem engine produces stems).
        let staging = if panel.keep_stem_audio && panel.mode == TranscriptionMode::SixStemHybrid {
            match tempfile::Builder::new()
                .prefix("overdaw-audio-to-midi-")
                .tempdir()
            {
                Ok(dir) => Some(dir),
                Err(err) => {
                    let message =
                        format!("Could not create a scratch folder for stem audio: {err}");
                    self.audio_to_midi.error = Some(message.clone());
                    self.set_status(message, true, ui_time);
                    return;
                }
            }
        } else {
            None
        };
        let config = PipelineConfig {
            source,
            enabled_stems,
            backend,
            transcription: TranscriptionConfig {
                onset_threshold: panel.onset_threshold.clamp(0.0, 1.0),
                frame_threshold: panel.frame_threshold.clamp(0.0, 1.0),
                min_note_secs: f64::from(panel.min_note_secs.clamp(0.01, 1.0)),
            }
            .sanitized(),
            // Staged in scratch space, never in the OS model cache: only
            // what the review commits is copied into project media.
            audio_staging_dir: staging.as_ref().map(|dir| dir.path().to_path_buf()),
            mode: panel.mode,
            prune_out_of_key_bleed: panel.prune_out_of_key_bleed,
        };
        let (rx, cancel) = match spawn_pipeline_with_quality(config, panel.quality) {
            Ok(handles) => handles,
            Err(err) => {
                let message = err.to_string();
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
                return;
            }
        };
        self.audio_to_midi.review = None;
        self.audio_to_midi.clip = None;
        self.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel,
            cancel_requested: false,
            project_generation: self.doc.generation,
            staging,
        });
        self.audio_to_midi.error = None;
        self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
        self.audio_to_midi.progress_fraction = 0.0;
        self.set_status("Analyzing audio to MIDI…", false, ui_time);
    }

    fn commit_reviewed_import(&mut self, ui_time: f64) {
        if let Some(message) = import_blocker(self.audio_to_midi.replace_existing, &self.recording)
        {
            self.set_status(message, true, ui_time);
            return;
        }
        self.flush_midi_learn_gesture();
        let Some(review) = self.audio_to_midi.review.take() else {
            return;
        };
        let track_choices: Vec<InstrumentChoice> = review
            .choices
            .iter()
            .cloned()
            .zip(review.enabled.iter().copied())
            .map(|(choice, on)| if on { choice } else { InstrumentChoice::Skip })
            .collect();
        let options = ImportOptions {
            quantize_strength: self.audio_to_midi.quantize_strength,
            quantize_per_instrument: self.audio_to_midi.quantize_per_instrument,
            align_to_beat: self.audio_to_midi.align_to_beat,
            adopt_bpm: self.audio_to_midi.adopt_bpm,
            replace_existing_tracks: self.audio_to_midi.replace_existing,
            match_mix_levels: self.audio_to_midi.match_mix_levels,
            include_muted_audio_stems: self.audio_to_midi.include_muted_audio_stems,
            soundfont_path: self.audio_to_midi.soundfont_path.clone(),
            follow_tempo_drift: self.audio_to_midi.follow_tempo_drift,
            track_choices,
        };
        // Never cut an import short at the track limit: check the whole
        // import against the free slots first and explain the shortfall.
        let needed = daw_transcribe::import_track_count(&review.result, &options);
        let existing = if options.replace_existing_tracks {
            0
        } else {
            self.project.tracks.len()
        };
        let free = daw_core::MAX_TRACKS.saturating_sub(existing);
        if needed > free {
            let message = format!(
                "This import needs {} but only {free} of {} are free. \
                 Turn off some instruments{} or enable \"Replace current tracks\".",
                crate::theme::counted(needed, "track"),
                daw_core::MAX_TRACKS,
                if options.include_muted_audio_stems {
                    " or the muted A/B audio stems"
                } else {
                    ""
                }
            );
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            self.audio_to_midi.review = Some(review);
            return;
        }
        // Copy only the media this import uses out of the scratch space
        // into project-owned storage (beside the project once saved;
        // "Collect media" moves it into Media/ like recordings).
        // Nothing is created on disk for a MIDI/GM-only import.
        let media_dir =
            crate::recording::recordings_dir(self.doc.path.as_deref()).join("Audio to MIDI");
        let result = match daw_transcribe::adopt_import_media(
            &review.result,
            &options.track_choices,
            options.include_muted_audio_stems,
            &media_dir,
        ) {
            Ok(adopted) => adopted,
            Err(err) => {
                let message = format!("Could not copy stem audio into the project: {err}");
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
                self.audio_to_midi.review = Some(review);
                return;
            }
        };
        self.snapshot_clap_states_into_project();
        let before = self.project.clone();
        let created = apply_import_result_with_options(&mut self.project, &result, &options);
        let committed = !created.is_empty() && {
            if self.commit_edit(&before, crate::edit::Sync::NONE) {
                true
            } else {
                // Rejected as a whole (too large to save).
                self.sync_selection_bounds();
                self.audio_to_midi.error =
                    Some("The import is too large to save; deselect some instruments.".to_owned());
                false
            }
        };
        if !committed {
            if created.is_empty() {
                self.project = before;
                self.sync_selection_bounds();
                let message =
                    "No tracks were added (check that at least one track is enabled)".to_owned();
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
            // Nothing references the copies made for this attempt.
            remove_adopted_media(&result);
            self.audio_to_midi.review = Some(review);
            return;
        }
        // Committed: the staged scratch space (and every stem the user did
        // not import) is deleted when `review` drops at the end.
        // The import may have pruned track-targeted MIDI mappings on
        // replace; release their CC ownership to match.
        self.sync_midi_mappings();
        self.audio_to_midi.open = false;
        self.audio_to_midi.error = None;
        self.audio_to_midi.replace_initialized = false;
        self.selected_track_id = Some(created[0]);
        self.selected_clip = first_selected_clip(&self.project, Some(created[0]));
        self.bottom_tab = crate::BottomTab::PianoRoll;
        self.focus.editor = crate::EditorFocus::PianoRoll;
        self.sync_project_to_engine(options.replace_existing_tracks, Some(ui_time));

        let note_count: usize = review
            .result
            .stems
            .iter()
            .zip(&options.track_choices)
            .filter(|(_, c)| !matches!(c, InstrumentChoice::Skip))
            .map(|(stem, _)| stem.notes.len())
            .sum();
        let tempo_note = review.result.bpm.map_or_else(
            || "tempo not detected".to_owned(),
            |bpm| format!("~{bpm:.1} BPM"),
        );
        self.set_status(
            format!(
                "Imported {}: {}, {}, {tempo_note} ({}, {})",
                review.result.title,
                crate::theme::counted(created.len(), "track"),
                crate::theme::counted(note_count, "note"),
                review.result.separator_label,
                review.result.transcriber_label
            ),
            false,
            ui_time,
        );
    }

    pub(crate) fn poll_audio_to_midi(&mut self, ui_time: f64) {
        self.poll_clip_tracks(ui_time);
        // Batch 2: harvest a finished SoundFont download even between jobs.
        if let Some(rx) = self.audio_to_midi.sf_download_rx.take() {
            match rx.try_recv() {
                Ok(Ok(path)) => {
                    self.audio_to_midi.sf_download_cancel = None;
                    self.audio_to_midi.soundfont_path = Some(path);
                    if let Some(review) = &mut self.audio_to_midi.review {
                        for (idx, stem) in review.result.stems.iter().enumerate() {
                            // Only upgrade untouched built-in defaults: an
                            // explicit CLAP choice (the user's pick, or an
                            // auto-match) must survive a background
                            // SoundFont download finishing, as must
                            // Skip/Sampled/AudioStem.
                            if !matches!(review.choices[idx], InstrumentChoice::BuiltIn(_)) {
                                continue;
                            }
                            review.choices[idx] = InstrumentChoice::GmSoundFont {
                                program: stem.gm_program,
                                drum_mode: stem.is_drum,
                            };
                        }
                    }
                    self.set_status("GM SoundFont ready", false, ui_time);
                }
                Ok(Err(message)) => {
                    self.audio_to_midi.sf_download_cancel = None;
                    let message = format!("SoundFont download failed: {message}");
                    self.audio_to_midi.error = Some(message.clone());
                    self.set_status(message, true, ui_time);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.audio_to_midi.sf_download_rx = Some(rx);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.audio_to_midi.sf_download_cancel = None;
                }
            }
        }
        if self.audio_to_midi.job.is_none() || self.edits.dragging() {
            return;
        }
        let (generation, cancel_requested) = {
            let Some(job) = &self.audio_to_midi.job else {
                return;
            };
            (job.project_generation, job.cancel_requested)
        };
        let mut disconnected = false;
        let mut drained: Vec<PipelineProgress> = Vec::new();
        {
            let job = self.audio_to_midi.job.as_ref().expect("checked job");
            loop {
                match job.progress.try_recv() {
                    Ok(event) => drained.push(event),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if drained.is_empty() && !disconnected {
            return;
        }
        let terminal = disconnected
            || drained.iter().any(|event| {
                matches!(
                    event,
                    PipelineProgress::Ready(_)
                        | PipelineProgress::Cancelled
                        | PipelineProgress::Error(_)
                )
            });
        if !cancel_requested
            && let Some(voice) = drained.iter().find_map(|event| match event {
                PipelineProgress::Learned(voice) => Some(*voice),
                _ => None,
            })
        {
            self.keep_voice(voice, ui_time);
        }

        if !terminal {
            if !cancel_requested {
                for event in &drained {
                    match event {
                        PipelineProgress::Downloading(frac) => {
                            self.audio_to_midi.stage = "Downloading / decoding…".to_owned();
                            self.audio_to_midi.progress_fraction = frac.clamp(0.0, 1.0) * 0.25;
                        }
                        PipelineProgress::SeparatingStems(frac) => {
                            self.audio_to_midi.stage = if self.audio_to_midi.mode
                                == TranscriptionMode::MuScriptorMultiInstrument
                            {
                                "Transcribing instruments (MuScriptor)…".to_owned()
                            } else {
                                "Separating 6 stems…".to_owned()
                            };
                            self.audio_to_midi.progress_fraction =
                                0.25 + frac.clamp(0.0, 1.0) * 0.40;
                        }
                        PipelineProgress::TranscribingStem(kind, frac) => {
                            self.audio_to_midi.stage = format!("Transcribing {}…", kind.label());
                            self.audio_to_midi.progress_fraction =
                                0.65 + frac.clamp(0.0, 1.0) * 0.35;
                        }
                        PipelineProgress::Warning(warning) => {
                            self.audio_to_midi.stage = warning.clone();
                        }
                        PipelineProgress::Learned(_)
                        | PipelineProgress::Ready(_)
                        | PipelineProgress::Cancelled
                        | PipelineProgress::Error(_) => {}
                    }
                }
            }
            return;
        }

        // Taking the job keeps its staging space alive only if the result
        // reaches review; every early return below drops (deletes) it.
        let clip_target = self.audio_to_midi.clip.take();
        let staging = self.audio_to_midi.job.take().and_then(|job| job.staging);
        self.audio_to_midi.progress_fraction = 0.0;
        self.audio_to_midi.stage.clear();

        if clip_target.is_some() {
            self.audio_to_midi.open = false;
        }
        if cancel_requested
            || drained
                .iter()
                .any(|event| matches!(event, PipelineProgress::Cancelled))
        {
            self.set_status("Audio-to-MIDI import cancelled", false, ui_time);
            return;
        }
        let failure = drained.iter().find_map(|event| match event {
            PipelineProgress::Error(message) => Some(message.clone()),
            _ => None,
        });
        let ready = drained.into_iter().find_map(|event| match event {
            PipelineProgress::Ready(result) => Some(result),
            _ => None,
        });
        if let Some(message) = failure {
            if message.trim().eq_ignore_ascii_case("cancelled") {
                self.set_status("Audio-to-MIDI import cancelled", false, ui_time);
            } else {
                self.audio_to_midi.error = Some(message.clone());
                self.set_status(message, true, ui_time);
            }
            return;
        }
        let Some(mut result) = ready else {
            let message = "the audio-to-MIDI worker stopped unexpectedly".to_owned();
            self.audio_to_midi.error = Some(message.clone());
            self.set_status(message, true, ui_time);
            return;
        };
        if generation != self.doc.generation {
            self.audio_to_midi.error = Some(
                "The project changed while analyzing; the result was discarded. Run again."
                    .to_owned(),
            );
            self.set_status("Import discarded: project changed", true, ui_time);
            return;
        }

        // Batch 2/3 smart defaults: sampled kit for drums when extracted,
        // GM SoundFont when available, otherwise the sculpted built-in.
        let sf2_ready = self.audio_to_midi.soundfont_path.is_some();
        let choices: Vec<InstrumentChoice> = result
            .stems
            .iter()
            .map(|s| {
                if s.kind == MidiStemKind::Drums && s.extracted_drum_kit.is_some() {
                    InstrumentChoice::SampledDrumKit
                } else if s.kind == MidiStemKind::Vocals && s.audio_stem_path.is_some() {
                    // A sung vocal as synth MIDI is rarely wanted; keep the
                    // real voice by default (editable in the review step).
                    InstrumentChoice::AudioStem
                } else if sf2_ready {
                    InstrumentChoice::GmSoundFont {
                        program: s.gm_program,
                        drum_mode: s.is_drum,
                    }
                } else {
                    InstrumentChoice::BuiltIn(s.role)
                }
            })
            .collect();
        let any_notes = result.stems.iter().any(|s| !s.notes.is_empty());
        // Keep quiet stems recoverable in review, including the original audio.
        let loudest = result
            .stems
            .iter()
            .filter(|s| !s.notes.is_empty())
            .map(|s| s.profile.rms_db)
            .fold(f32::NEG_INFINITY, f32::max);
        let mut enabled = Vec::new();
        for s in &result.stems {
            let weak = self.audio_to_midi.mode == TranscriptionMode::SixStemHybrid
                && !s.notes.is_empty()
                && s.profile.rms_db < loudest - 30.;
            if weak {
                result.warnings.push(format!(
                    "{} is over 30 dB quieter than the strongest track. Left unchecked for review.",
                    s.name
                ));
            }
            enabled.push(!any_notes || (!s.notes.is_empty() && !weak));
        }
        if let Some(target) = clip_target {
            self.audio_to_midi.correction = correction::Editor::new(&result, 0);
            if self.audio_to_midi.correction.is_none() {
                self.set_status("The selected clip has no audio to review", true, ui_time);
                return;
            }
            self.audio_to_midi.clip = Some(target);
        }
        self.audio_to_midi.review = Some(PendingReview {
            result: *result,
            choices,
            enabled,
            _staging: staging,
        });
        self.audio_to_midi.open = true;
        self.audio_to_midi.error = None;
        self.set_status(
            if self.audio_to_midi.clip.is_some() {
                "Analysis complete — correct the clip notes"
            } else {
                "Analysis complete — review and choose instruments"
            },
            false,
            ui_time,
        );
    }

    pub(crate) fn draw_audio_to_midi_panel(&mut self, ctx: &egui::Context, ui_time: f64) {
        if !self.audio_to_midi.open {
            self.audio_to_midi.replace_initialized = false;
            return;
        }
        if self.audio_to_midi.correction.is_some() {
            self.draw_correction(ctx, ui_time);
            return;
        }
        if self.audio_to_midi.clip_tracks.is_some()
            || (self.audio_to_midi.clip.is_some() && self.audio_to_midi.job.is_some())
        {
            let progress =
                egui::Modal::new(egui::Id::unique("audio_to_midi_import")).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&self.audio_to_midi.stage);
                    });
                    if ui.button("Cancel").clicked() {
                        self.audio_to_midi.cancel();
                    }
                });
            if self
                .focus
                .modal_should_close(&progress, crate::modal_focus::Modal::AudioImport)
            {
                self.audio_to_midi.cancel();
            }
            return;
        }
        if !self.audio_to_midi.replace_initialized {
            self.audio_to_midi.replace_existing = is_unmodified_starter_project(self);
            self.audio_to_midi.replace_initialized = true;
        }

        let discovered_instruments: Vec<ClapPluginConfig> = self
            .clap
            .discovered
            .iter()
            .filter(|p| p.is_instrument)
            .map(|p| ClapPluginConfig {
                bundle_path: p.path.to_string_lossy().into_owned(),
                plugin_id: p.id.clone(),
                plugin_name: p.name.clone(),
                ..Default::default()
            })
            .collect();

        let mut correct = None;
        let mut start_clicked = false;
        let mut apply_clicked = false;
        let mut back_clicked = false;
        let mut browse_clicked = false;
        let mut cancel_clicked = false;
        let mut close_clicked = false;
        let mut sf_download_clicked = false;

        let modal = egui::Modal::new(egui::Id::unique("audio_to_midi_import")).show(ctx, |ui| {
            let reviewing = self.audio_to_midi.review.is_some();
            let modal_w = (ctx.content_rect().width() - 48.).clamp(320., if reviewing { 700. } else { 540. });
            ui.set_width(modal_w);
            ui.label(
                crate::theme::heading(if reviewing {
                    "Review & Choose Instruments"
                } else if cfg!(feature = "youtube") {
                    "Import Audio / YouTube to MIDI"
                } else {
                    "Import Audio to MIDI"
                })
                .size(15.0),
            );
            ui.add_space(4.0);

            if let Some(review) = &mut self.audio_to_midi.review {
                let tempo_str = review.result.bpm.map_or_else(
                    || "Unknown BPM".to_owned(),
                    |bpm| format!("{bpm:.1} BPM"),
                );
                let key_str = review
                    .result
                    .detected_key
                    .map_or_else(String::new, |k| format!(" · Key: {}", k.label()));
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {:.1}s · {} · {} · {}{}",
                        review.result.title,
                        review.result.duration_secs,
                        tempo_str,
                        review.result.separator_label,
                        review.result.transcriber_label,
                        key_str
                    ))
                    .size(12.0)
                    .color(crate::theme::palette::text_muted()),
                );
                for warning in &review.result.warnings {
                    ui.label(
                        egui::RichText::new(warning)
                            .size(12.0)
                            .color(ui.visuals().error_fg_color),
                    );
                }
                ui.add_space(6.0);
                // Batch 2: one-click GM SoundFont download when none is cached.
                if self.audio_to_midi.soundfont_path.is_none() {
                    egui::Frame::new()
                        .fill(crate::theme::palette::bg2())
                        .corner_radius(crate::theme::radius::SM)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    "Realistic GM instruments need a SoundFont: download \
                                     MuseScore General (MIT, ~215 MB) for pianos, guitars, \
                                     strings & drums.",
                                );
                                if self.audio_to_midi.sf_download_rx.is_some() {
                                    let frac = f32::from_bits(
                                        self.audio_to_midi
                                            .sf_download_progress
                                            .load(Ordering::Relaxed),
                                    )
                                    .clamp(0.0, 1.0);
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .desired_width(140.0)
                                            .text(format!("{:.0}%", frac * 100.0)),
                                    );
                                } else if ui
                                    .add(crate::theme::Button::new("Download SoundFont").small())
                                    .clicked()
                                {
                                    sf_download_clicked = true;
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
                // Batch 3: one-click instrumentation palettes for every track.
                ui.horizontal_wrapped(|ui| {
                    ui.label("Assign all:");
                    if ui
                        .add_enabled(
                            self.audio_to_midi.soundfont_path.is_some(),
                            crate::theme::Button::new("GM SoundFont").small(),
                        )
                        .clicked()
                    {
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            review.choices[i] = InstrumentChoice::GmSoundFont {
                                program: stem.gm_program,
                                drum_mode: stem.is_drum,
                            };
                        }
                    }
                    if ui
                        .add(crate::theme::Button::new("Auto-Match CLAPs").small())
                        .on_hover_text("Match each track to your installed third-party CLAP plug-ins (falls back to GM/Built-in)")
                        .clicked()
                    {
                        let gm_ready = self.audio_to_midi.soundfont_path.is_some();
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            // No qualifying plug-in: an explicit GM/built-in
                            // fallback, never a random unrelated instrument.
                            review.choices[i] = crate::clap_matcher::match_installed_clap(
                                stem.role,
                                stem.gm_program,
                                &self.clap.discovered,
                            )
                            .unwrap_or(if gm_ready {
                                InstrumentChoice::GmSoundFont {
                                    program: stem.gm_program,
                                    drum_mode: stem.is_drum,
                                }
                            } else {
                                InstrumentChoice::BuiltIn(stem.role)
                            });
                        }
                    }
                    if ui
                        .add(crate::theme::Button::new("Built-in Synths").small())
                        .clicked()
                    {
                        for (i, stem) in review.result.stems.iter().enumerate() {
                            review.choices[i] = InstrumentChoice::BuiltIn(stem.role);
                        }
                    }
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height()-430.).clamp(90.,360.))
                    .show(ui, |ui| {
                        for (idx, stem) in review.result.stems.iter().enumerate() {
                            egui::Frame::new()
                                .fill(crate::theme::palette::bg2())
                                .corner_radius(crate::theme::radius::SM)
                                .inner_margin(egui::Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        crate::theme::checkbox(ui, &mut review.enabled[idx], "");
                                        let midi= !matches!(review.choices[idx],InstrumentChoice::AudioStem|InstrumentChoice::SampledDrumKit);
                                        if ui.add_enabled(midi && review.result.source_audio.is_some(),egui::Button::new("Edit notes").small())
                                            .on_disabled_hover_text("Choose a MIDI instrument first. Sampled kits use a separate pad mapping.")
                                            .clicked(){correct=Some(idx);}
                                        ui.vertical(|ui| {
                                            ui.set_max_width((ui.available_width() - 224.).max(120.));
                                            ui.add(egui::Label::new(egui::RichText::new(&stem.name).strong()).truncate()).on_hover_text(&stem.name);
                                            let pan_label = crate::mixer::format_pan(stem.profile.pan);
                                            let bend_info = if stem.control_events.is_empty() {
                                                ""
                                            } else {
                                                " · pitch bend"
                                            };
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} · {} notes · {:.0} LUFS · {}{}",
                                                    stem.kind.label(),
                                                    stem.notes.len(),
                                                    stem.profile.integrated_lufs.max(-60.0),
                                                    pan_label,
                                                    bend_info
                                                ))
                                                .size(12.0)
                                                .color(crate::theme::palette::text_faint()),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let current = &mut review.choices[idx];
                                                egui::ComboBox::from_id_salt((
                                                    "a2m_inst_choice",
                                                    idx,
                                                ))
                                                .width(210.0)
                                                .selected_text(choice_label(current))
                                                .show_picker(ui, |ui| {
                                                    if stem.extracted_drum_kit.is_some() {
                                                        ui.selectable_value(
                                                            current,
                                                            InstrumentChoice::SampledDrumKit,
                                                            "Sampled Drum Kit from Song (Drum Rack)",
                                                        );
                                                    }
                                                    if stem.audio_stem_path.is_some() {
                                                        ui.selectable_value(
                                                            current,
                                                            InstrumentChoice::AudioStem,
                                                            "Keep as Original Audio Stem",
                                                        );
                                                    }
                                                    if self.audio_to_midi.soundfont_path.is_some() {
                                                        ui.separator();
                                                        ui.label(
                                                            egui::RichText::new("GM SoundFont")
                                                                .small()
                                                                .strong(),
                                                        );
                                                        if stem.is_drum {
                                                            ui.selectable_value(
                                                                current,
                                                                InstrumentChoice::GmSoundFont {
                                                                    program: 0,
                                                                    drum_mode: true,
                                                                },
                                                                "GM Drum Kit (Standard)",
                                                            );
                                                            ui.selectable_value(
                                                                current,
                                                                InstrumentChoice::GmSoundFont {
                                                                    program: 25,
                                                                    drum_mode: true,
                                                                },
                                                                "GM Drum Kit (808 / Electronic)",
                                                            );
                                                        } else {
                                                            for (prog, name) in
                                                                daw_plugins::GM_PROGRAM_NAMES
                                                                    .iter()
                                                                    .enumerate()
                                                            {
                                                                ui.selectable_value(
                                                                    current,
                                                                    InstrumentChoice::GmSoundFont {
                                                                        program: prog as u8,
                                                                        drum_mode: false,
                                                                    },
                                                                    *name,
                                                                );
                                                            }
                                                        }
                                                    }
                                                    ui.separator();
                                                    ui.label(
                                                        egui::RichText::new("Built-in Sculpted")
                                                            .small()
                                                            .strong(),
                                                    );
                                                    for role in InstrumentRole::ALL {
                                                        let opt = InstrumentChoice::BuiltIn(role);
                                                        ui.selectable_value(
                                                            current,
                                                            opt,
                                                            role.label(),
                                                        );
                                                    }
                                                    if !discovered_instruments.is_empty() {
                                                        ui.separator();
                                                        ui.label(
                                                            egui::RichText::new(
                                                                "Installed CLAP Instruments",
                                                            )
                                                            .small()
                                                            .strong(),
                                                        );
                                                        for cfg in &discovered_instruments {
                                                            let opt =
                                                                InstrumentChoice::Clap(cfg.clone());
                                                            ui.selectable_value(
                                                                current,
                                                                opt,
                                                                format!("CLAP: {}", cfg.plugin_name),
                                                            );
                                                        }
                                                    }
                                                });
                                            },
                                        );
                                    });
                                });
                            ui.add_space(4.0);
                        }
                    });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    crate::theme::checkbox(
 ui,
                        &mut self.audio_to_midi.replace_existing,
                        "Replace current tracks",
                    )
                    .on_hover_text(
                        "Clears existing tracks (like the starter demo) and sets project BPM & loop to the song",
                    );
                    crate::theme::checkbox(ui, &mut self.audio_to_midi.adopt_bpm, "Adopt BPM");
                    crate::theme::checkbox(ui, &mut self.audio_to_midi.align_to_beat, "Align beat 1");
                    crate::theme::checkbox(
 ui,
                        &mut self.audio_to_midi.match_mix_levels,
                        "Match stem volume & pan",
                    );
                    crate::theme::checkbox(
 ui,
                        &mut self.audio_to_midi.include_muted_audio_stems,
                        "Add muted original audio stems (A/B compare)",
                    );
                    if !review.result.tempo_points.is_empty() {
                        crate::theme::checkbox(
 ui,
                            &mut self.audio_to_midi.follow_tempo_drift,
                            "Follow tempo drift (tempo map)",
                        );
                    }
                });
                if self.audio_to_midi.align_to_beat {
                    let phase=review.result.beat_phase_secs;
                    let count=review.result.stems.iter().zip(&review.enabled).filter(|(_,on)|**on).flat_map(|(s,_)|&s.notes).filter(|n|n.start_secs<phase).count();
                    if count>0 {
                        ui.horizontal_wrapped(|ui|{
                            ui.weak(format!("Beat alignment trims or drops {count} pickup notes."));
                            if ui.button("Keep pickups").clicked(){ self.audio_to_midi.align_to_beat=false; }
                        });
                    }
                }
                ui.horizontal(|ui| {
                    ui.label("Quantize");
                    let current = (
                        self.audio_to_midi.quantize_strength,
                        self.audio_to_midi.quantize_per_instrument,
                    );
                    egui::ComboBox::from_id_salt("a2m_quantize_review")
                        .selected_text(quantize_label(current.0, current.1))
                        .show_picker(ui, |ui| {
                            for (strength, per_instrument) in
                                [(0.0, false), (0.0, true), (0.5, false), (1.0, false)]
                            {
                                let selected = (current.0 - strength).abs() < 1e-6
                                    && current.1 == per_instrument;
                                if ui
                                    .selectable_label(
                                        selected,
                                        quantize_label(strength, per_instrument),
                                    )
                                    .clicked()
                                {
                                    self.audio_to_midi.quantize_strength = strength;
                                    self.audio_to_midi.quantize_per_instrument = per_instrument;
                                }
                            }
                        });
                });
                if let Some(error) = &self.audio_to_midi.error {
                    ui.add_space(6.0);
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                let blocker = import_blocker(self.audio_to_midi.replace_existing, &self.recording);
                if let Some(message) = blocker {
                    ui.label(message);
                }
                ui.add_space(10.0);
                crate::theme::footer(ui, |ui| {
                    use crate::theme::{Button, Kind};
                    let can_add = blocker.is_none() && review.enabled.iter().any(|&on| on);
                    if ui
                        .add_enabled(can_add, Button::primary("Add to Project").min_width(110.0))
                        .clicked()
                    {
                        apply_clicked = true;
                    }
                    if ui.add(Button::new("Back").kind(Kind::Ghost)).clicked() {
                        back_clicked = true;
                    }
                    if ui.add(Button::new("Close").kind(Kind::Ghost)).clicked() {
                        close_clicked = true;
                    }
                });
                return;
            }

            ui.label(
                egui::RichText::new(
                    "Separates the song into 6 stems (Drums, Bass, Guitar, Piano, Synth/Other, \
                     Vocals), transcribes each with pitch bend & dynamics, and lets you pick \
                     instruments before adding to your project.",
                )
                .color(crate::theme::palette::text_muted()),
            );
            ui.add_space(8.0);

            if !cfg!(feature = "neural") {
                egui::Frame::new()
                    .fill(crate::theme::palette::card())
                    .corner_radius(crate::theme::radius::SM)
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "This version uses the standard converter. Clear, single-instrument \
                                 recordings convert best; check the result of a full mix by ear.",
                            )
                            .size(12.0)
                            .color(crate::theme::palette::text_muted()),
                        );
                    });
                ui.add_space(8.0);
            }

            let running = self.audio_to_midi.is_running();
            let cancelling = self
                .audio_to_midi
                .job
                .as_ref()
                .is_some_and(|job| job.cancel_requested);

            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 220.).clamp(110., 460.))
                .show(ui, |ui| {
                    let inner_w = modal_w - 24.;
                    ui.set_width(inner_w);
                    ui.add_enabled_ui(!running, |ui| {
                        #[cfg(feature = "youtube")]
                        ui.horizontal(|ui| {
                            ui.label("YouTube URL");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.audio_to_midi.url)
                                    .hint_text("https://www.youtube.com/watch?v=…")
                                    .desired_width((inner_w - 156.).max(120.)),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Audio file");
                            let name = self.audio_to_midi.file_path.as_ref().map_or_else(
                                || "No file chosen".to_owned(),
                                |path| {
                                    path.file_name().map_or_else(
                                        || path.display().to_string(),
                                        |n| n.to_string_lossy().into_owned(),
                                    )
                                },
                            );
                            ui.label(
                                egui::RichText::new(name)
                                    .color(crate::theme::palette::text_muted()),
                            );
                            if ui.button("Browse…").clicked() {
                                browse_clicked = true;
                            }
                        });
                        ui.add_space(6.0);
                        self.audio_to_midi.draw_source_options(ui);
                        ui.horizontal_wrapped(|ui| {
                            crate::theme::checkbox(
 ui,
                                &mut self.audio_to_midi.replace_existing,
                                "Replace current tracks",
                            );
                            crate::theme::checkbox(ui, &mut self.audio_to_midi.adopt_bpm, "Adopt BPM");
                            crate::theme::checkbox(ui, &mut self.audio_to_midi.align_to_beat, "Align beat 1");
                            crate::theme::checkbox(
 ui,
                                &mut self.audio_to_midi.prune_out_of_key_bleed,
                                "Clean out-of-key bleed",
                            )
                            .on_hover_text(
                                "Detect the song key and softly prune short, quiet out-of-key bleed notes",
                            );
                            ui.add_enabled(
                                self.audio_to_midi.mode == TranscriptionMode::SixStemHybrid,
                                crate::theme::Check::new(
                                    &mut self.audio_to_midi.keep_stem_audio,
                                    "Offer stem audio & sampled drum kit",
                                ),
                            )
                            .on_hover_text(
                                "Keeps the separated stem audio while you review, so a stem can stay as real audio \
                                 or the song's own drum hits can become a Drum Rack. Only what you import is \
                                 copied next to the project; the rest is deleted. Turn off for MIDI-only imports.",
                            );
                        });
                    });

                    if running {
                        ui.add_space(8.0);
                        let percent = self.audio_to_midi.progress_fraction * 100.0;
                        ui.add(
                            egui::ProgressBar::new(self.audio_to_midi.progress_fraction)
                                .desired_width(inner_w)
                                .text(format!("{} — {percent:.0}%", self.audio_to_midi.stage)),
                        );
                    }
                    if let Some(error) = &self.audio_to_midi.error {
                        ui.add_space(6.0);
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                });

            ui.add_space(12.0);
            crate::theme::footer(ui, |ui| {
                use crate::theme::{Button, Kind};
                let has_stems = !self.audio_to_midi.enabled_stems().is_empty()
                    || self.audio_to_midi.mode
                        == TranscriptionMode::MuScriptorMultiInstrument;
                let can_start = !running && self.audio_to_midi.has_source() && has_stems;
                if ui
                    .add_enabled(can_start, Button::primary("Analyze").min_width(92.0))
                    .clicked()
                {
                    start_clicked = true;
                }
                if running {
                    if cancelling {
                        ui.add_enabled(false, Button::danger("Cancelling…"));
                    } else if ui.add(Button::danger("Cancel")).clicked() {
                        cancel_clicked = true;
                    }
                }
                if ui.add(Button::new("Close").kind(Kind::Ghost)).clicked() {
                    close_clicked = true;
                }
            });
        });

        if let Some(index) = correct
            && let Some(review) = self.audio_to_midi.review.as_ref()
        {
            self.audio_to_midi.correction = correction::Editor::new(&review.result, index);
        }
        if start_clicked {
            self.start_audio_to_midi_import(ui_time);
        }
        if apply_clicked {
            self.commit_reviewed_import(ui_time);
        }
        if back_clicked {
            self.audio_to_midi.review = None;
        }
        if cancel_clicked {
            self.audio_to_midi.cancel();
            self.audio_to_midi.stage = "Cancelling…".to_owned();
        }
        if browse_clicked {
            self.files.picker = Some(FilePicker::AudioToMidiAudio);
        }
        if sf_download_clicked {
            self.audio_to_midi.start_soundfont_download();
        }
        if close_clicked
            || (self
                .focus
                .modal_should_close(&modal, crate::modal_focus::Modal::AudioImport)
                && !self.audio_to_midi.is_running())
        {
            self.audio_to_midi.abandon();
        }
    }
}

fn quantize_label(strength: f32, per_instrument: bool) -> &'static str {
    if per_instrument {
        "Per instrument (drums 100%, bass/keys/guitar 50%, vocals/other 25%)"
    } else if strength <= 0.01 {
        "Off (original feel)"
    } else if strength < 0.85 {
        "Gentle (50% to 1/16)"
    } else {
        "Strict (100% 1/16)"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "neural"))]
    use std::f32::consts::TAU;

    #[test]
    fn default_replacement_requires_an_empty_starter() {
        let mut app = DawApp::new();
        app.project = crate::empty_project();
        assert!(is_unmodified_starter_project(&app));
        let id = app.project.tracks[0].id;
        app.project
            .add_audio_clip(id, "Take", "take.wav", 0, 1920)
            .unwrap();
        assert!(!is_unmodified_starter_project(&app));
    }

    #[cfg(not(feature = "neural"))]
    fn write_tone_wav(path: &std::path::Path) {
        let mut interleaved = Vec::with_capacity(44_100 * 2);
        for i in 0..44_100 {
            let t = i as f32 / 44_100.0;
            let mut sample = if t < 0.45 {
                0.5 * (TAU * 440.0 * t).sin()
            } else {
                0.5 * (TAU * 523.25 * t).sin()
            };
            let kick_t = t - 0.25;
            if kick_t >= 0.0 {
                sample += 0.8 * (TAU * 55.0 * t).sin() * (-kick_t * 25.0).exp();
            }
            interleaved.push(sample);
            interleaved.push(sample);
        }
        daw_engine::write_recording_wav(path, 44_100, &interleaved).unwrap();
    }

    #[cfg(any(not(feature = "neural"), feature = "youtube"))]
    fn wait_for_pipeline(app: &mut DawApp, seconds: u64) {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::{Duration, Instant};

        let Some(job) = app.audio_to_midi.job.as_mut() else {
            return;
        };
        // Block only in the test harness. Forward every real progress event
        // to the normal UI poll, including terminal events and disconnection.
        let (tx, ready) = channel();
        let worker = std::mem::replace(&mut job.progress, ready);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match worker.recv_timeout(remaining) {
                Ok(event) => tx.send(event).unwrap(),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    drop(tx);
                    app.poll_audio_to_midi(0.1);
                    assert!(!app.audio_to_midi.is_running(), "disconnected job cleared");
                    return;
                }
            }
            app.poll_audio_to_midi(0.1);
            if !app.audio_to_midi.is_running() {
                return;
            }
        }
        panic!("pipeline timed out at {:?}", app.audio_to_midi.stage);
    }

    #[test]
    fn direct_source_options_ignore_full_song_checkboxes() {
        let mut panel = AudioToMidiPanel::default();
        assert_eq!(panel.enabled_stems(), vec![MidiStemKind::Other]);
        panel.mode = TranscriptionMode::Melody;
        assert_eq!(panel.enabled_stems(), vec![MidiStemKind::Vocals]);
        panel.mode = TranscriptionMode::Drums;
        assert_eq!(panel.enabled_stems(), vec![MidiStemKind::Drums]);
        panel.mode = TranscriptionMode::SixStemHybrid;
        assert_eq!(panel.enabled_stems(), MidiStemKind::ALL);
    }

    #[cfg(not(feature = "neural"))]
    fn start_panel_import(app: &mut DawApp, path: PathBuf) {
        app.audio_to_midi.set_file_path(path);
        app.audio_to_midi.mode = TranscriptionMode::SixStemHybrid;
        app.audio_to_midi.stem_bass = false;
        app.audio_to_midi.stem_guitar = false;
        app.audio_to_midi.stem_piano = false;
        app.audio_to_midi.stem_vocals = false;
        app.audio_to_midi.replace_existing = false;
        app.start_audio_to_midi_import(0.0);
        assert!(app.audio_to_midi.is_running(), "worker started");
    }

    #[cfg(not(feature = "neural"))]
    fn wait_for_review(app: &mut DawApp) {
        // This is a real DSP import running alongside the whole UI suite.
        // The watchdog catches a stuck worker; it is not a speed benchmark.
        wait_for_pipeline(app, 120);
        assert!(
            app.audio_to_midi.error.is_none(),
            "panel error: {:?}",
            app.audio_to_midi.error
        );
        assert!(app.audio_to_midi.review.is_some(), "review pending");
    }

    // The panel's local backend is the real pipeline; with a neural engine
    // that would download ~258 MB of models during `cargo test`. The engine
    // layer covers the ONNX path with its own ignored smoke tests.
    #[cfg(not(feature = "neural"))]
    #[test]
    fn panel_import_lands_tracks_and_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);

        let mut app = DawApp::new();
        // Imported media lands beside the (saved) project, not in the
        // user's data folder.
        app.doc.path = Some(dir.path().join("Song.overdaw"));
        let track_count_before = app.project.tracks.len();
        start_panel_import(&mut app, path);
        let staging = app
            .audio_to_midi
            .job
            .as_ref()
            .and_then(|job| job.staging.as_ref())
            .map(|dir| dir.path().to_path_buf())
            .expect("stem audio is staged in scratch space");
        assert!(
            !staging.starts_with(daw_transcribe::model_cache_dir()),
            "never in the OS model cache"
        );

        wait_for_review(&mut app);
        app.commit_reviewed_import(0.1);
        // Drums + Other (Melody) tracks were added with notes at bar 1.
        assert_eq!(app.project.tracks.len(), track_count_before + 2);
        let new_tracks: Vec<_> = app.project.tracks.iter().skip(track_count_before).collect();
        let total_notes: usize = new_tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.notes.len())
            .sum();
        assert!(total_notes > 0, "transcribed notes landed: {new_tracks:?}");
        assert!(
            new_tracks.iter().all(|track| {
                track.clips.len() == 1 && track.clips.iter().all(|clip| clip.start_tick == 0)
            }),
            "exactly one clip per stem at bar 1: {new_tracks:?}"
        );
        // The drum stem carries a drum instrument: the Batch 2 sampled kit
        // (Drum Rack) when extraction found clean hits in this tone, else
        // the built-in GM drum instrument.
        let drums = new_tracks
            .iter()
            .find(|track| track.name == "Drums")
            .expect("drums track");
        let drum_plugin = drums
            .clap_instrument
            .as_ref()
            .map(|cfg| cfg.plugin_id.as_str());
        assert!(
            matches!(
                drum_plugin,
                Some(daw_plugins::DRUMS_ID) | Some(daw_plugins::DRUM_RACK_ID)
            ),
            "drums track uses a drum instrument, got {drum_plugin:?}"
        );
        // Every referenced sample is project media that outlives the
        // scratch space, which is gone once the import is committed.
        if let Some(cfg) = &drums.clap_instrument {
            for sample in daw_engine::sample_refs::sample_ref_paths(&cfg.plugin_id, &cfg.state_blob)
            {
                assert!(
                    std::path::Path::new(&sample).starts_with(dir.path()),
                    "{sample} is project media"
                );
                assert!(std::path::Path::new(&sample).is_file());
            }
        }
        assert!(!staging.exists(), "scratch stems deleted after the import");
        assert!(app.edits.can_undo(), "import is one undo step");

        // Undo removes the imported tracks again; redo restores them.
        app.perform_undo(0.2);
        assert_eq!(app.project.tracks.len(), track_count_before);
        app.perform_redo(0.3);
        assert_eq!(app.project.tracks.len(), track_count_before + 2);
    }

    // Section B: undoing a conversion import must remove the generated
    // tracks/clips exactly (pre-import project restored, no orphan ids in
    // selection, timeline selection, or the engine track registry).
    #[cfg(not(feature = "neural"))]
    #[test]
    fn panel_import_undo_leaves_no_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beat.wav");
        write_tone_wav(&path);

        let mut app = DawApp::new();
        let before = app.project.clone();
        start_panel_import(&mut app, path);
        wait_for_review(&mut app);
        app.commit_reviewed_import(0.1);
        let generated_ids: Vec<u64> = app
            .project
            .tracks
            .iter()
            .filter(|track| !before.tracks.iter().any(|old| old.id == track.id))
            .map(|track| track.id)
            .collect();
        assert!(!generated_ids.is_empty(), "import generated tracks");
        assert!(
            generated_ids
                .iter()
                .all(|id| app.selected_track_id == Some(*id) || app.project.track(*id).is_some()),
        );

        app.perform_undo(0.2);
        // update() runs this every frame; call it here for the same effect.
        app.sync_selection_bounds();

        assert!(
            !daw_core::unsaved_change(&app.project, &before),
            "undo restores the exact pre-import project"
        );
        for id in &generated_ids {
            assert!(
                app.project.track(*id).is_none(),
                "generated track {id} still in project after undo"
            );
            assert!(
                !app.engine_track_ids.contains(id),
                "generated track {id} still in engine_track_ids after undo"
            );
        }
        if let Some(tid) = app.selected_track_id {
            assert!(
                app.project.track(tid).is_some(),
                "selected_track_id {tid} dangles after undo"
            );
        }
        if let Some(clip) = app.selected_clip {
            let tid = app.selected_track_id.expect("clip implies a track");
            assert!(
                clip.bounds(&app.project, tid).is_some(),
                "selected_clip dangles after undo"
            );
        }
        for &(tid, clip) in &app.timeline.selection {
            assert!(
                clip.bounds(&app.project, tid).is_some(),
                "timeline selection ({tid}, {clip:?}) dangles after undo"
            );
        }
    }

    fn empty_result() -> daw_transcribe::ImportResult {
        daw_transcribe::ImportResult {
            source_audio: None,
            title: "test".to_owned(),
            bpm: None,
            beat_phase_secs: 0.0,
            duration_secs: 0.0,
            stems: Vec::new(),
            separator_label: "stub".to_owned(),
            transcriber_label: "stub".to_owned(),
            detected_key: None,
            tempo_points: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Installs a fake job whose channel delivers `event` on the next poll.
    fn fake_job(
        app: &mut DawApp,
        event: PipelineProgress,
        cancel_requested: bool,
        generation_offset: u64,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(event).unwrap();
        // Keep the sender alive for the test, or the receiver reports
        // Disconnected after the queued event and looks terminal.
        std::mem::forget(tx);
        app.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_requested,
            project_generation: app.doc.generation.wrapping_add(generation_offset),
            staging: None,
        });
    }

    #[test]
    fn learned_beatbox_sounds_are_kept_for_the_next_recording() {
        let text = "7 ".repeat(72) + "4 5 6";
        let voice = Voice::from_text(&text).unwrap();
        let mut app = DawApp::new();
        assert!(app.audio_to_midi.teach);
        fake_job(&mut app, PipelineProgress::Learned(voice), false, 0);
        app.poll_audio_to_midi(0.0);
        assert!(
            app.audio_to_midi.is_running(),
            "the beat is still being read"
        );
        assert!(!app.audio_to_midi.teach);
        assert_eq!(app.audio_to_midi.voice, Some(voice));
        assert_eq!(saved_voice(), Some(voice));
    }

    #[test]
    fn cancelled_or_failed_jobs_delete_their_staged_stems() {
        for event in [
            PipelineProgress::Cancelled,
            PipelineProgress::Error("boom".to_owned()),
        ] {
            let mut app = DawApp::new();
            fake_job(&mut app, event, false, 0);
            let staging = tempfile::tempdir().unwrap();
            let staged = staging.path().join("stems").join("song-drums.wav");
            std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
            std::fs::write(&staged, b"x").unwrap();
            let root = staging.path().to_path_buf();
            app.audio_to_midi.job.as_mut().unwrap().staging = Some(staging);
            app.poll_audio_to_midi(0.0);
            assert!(!app.audio_to_midi.is_running());
            assert!(!root.exists(), "staged stems removed");
        }
    }

    fn bass_stem() -> daw_transcribe::StemTranscription {
        daw_transcribe::StemTranscription {
            kind: MidiStemKind::Bass,
            name: "Bass".to_owned(),
            role: InstrumentRole::classify(MidiStemKind::Bass, &Default::default()),
            gm_program: 33,
            is_drum: false,
            profile: Default::default(),
            notes: Vec::new(),
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        }
    }

    fn import_during_finalization(replace: bool) {
        use crate::recording::tests::{stop_mixed_take, wait_for_recording};

        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("Song.overdaw.json"));
        let keys = app.project.tracks[0].id;
        let mic = app.project.add_track("Mic").unwrap();
        let mut result = empty_result();
        result.duration_secs = 2.0;
        result.stems = vec![bass_stem()];
        app.audio_to_midi.replace_existing = replace;
        app.audio_to_midi.review = Some(PendingReview {
            choices: vec![InstrumentChoice::BuiltIn(result.stems[0].role)],
            enabled: vec![true],
            result,
            _staging: None,
        });

        stop_mixed_take(&mut app, keys, mic);
        app.commit_reviewed_import(0.1);
        if replace {
            assert!(app.audio_to_midi.review.is_some(), "review kept for retry");
            assert_eq!(app.edits.undo_len(), 0);
            assert_eq!(app.project.tracks.len(), 2);
        } else {
            assert!(app.audio_to_midi.review.is_none(), "append committed");
            assert_eq!(app.project.tracks.len(), 3);
        }
        wait_for_recording(&mut app);
        assert!(app.recording.unsaved_takes.is_empty());
        assert_eq!(app.project.track(keys).unwrap().clips[0].notes[0].pitch, 60);
        assert_eq!(app.project.track(mic).unwrap().audio_clips.len(), 1);

        if replace {
            // An explicit retry can now replace tracks. Undo must restore
            // the landed take, not the pre-recording project.
            let recorded = app.project.clone();
            app.commit_reviewed_import(0.2);
            assert!(app.audio_to_midi.review.is_none());
            assert_eq!(app.project.tracks.len(), 1);
            app.perform_undo(0.3);
            assert!(!daw_core::unsaved_change(&app.project, &recorded));
        }
    }

    #[test]
    fn replace_waits_for_finalizing_mixed_take_and_keeps_review() {
        import_during_finalization(true);
    }

    #[test]
    fn append_preserves_finalizing_mixed_take() {
        import_during_finalization(false);
    }

    #[test]
    fn import_larger_than_the_free_track_slots_is_refused_whole() {
        let mut app = DawApp::new();
        while app.project.add_track("Filler").is_some() {}
        let tracks_before = app.project.tracks.len();
        let mut result = empty_result();
        result.duration_secs = 2.0;
        let stem = bass_stem();
        result.stems = vec![stem.clone(), stem];
        app.audio_to_midi.replace_existing = false;
        app.audio_to_midi.review = Some(PendingReview {
            choices: vec![InstrumentChoice::BuiltIn(result.stems[0].role); 2],
            enabled: vec![true, true],
            result,
            _staging: None,
        });
        app.commit_reviewed_import(0.0);
        assert_eq!(
            app.project.tracks.len(),
            tracks_before,
            "nothing partially added"
        );
        assert!(
            app.audio_to_midi.review.is_some(),
            "review kept for adjustment"
        );
        let error = app.audio_to_midi.error.clone().unwrap_or_default();
        assert!(error.contains("needs 2 tracks"), "{error}");
    }

    #[test]
    fn stale_generation_discards_a_finished_import() {
        let mut app = DawApp::new();
        let before = app.project.tracks.len();
        fake_job(
            &mut app,
            PipelineProgress::Ready(Box::new(empty_result())),
            false,
            1, // simulate a project switch after the import started
        );
        app.poll_audio_to_midi(0.0);
        assert!(!app.audio_to_midi.is_running());
        assert_eq!(app.project.tracks.len(), before, "no tracks attached");
        let error = app.audio_to_midi.error.clone().expect("error shown");
        assert!(error.contains("project changed"), "{error}");
    }

    #[test]
    fn cancel_discards_a_ready_result_without_an_error() {
        let mut app = DawApp::new();
        let before = app.project.tracks.len();
        fake_job(
            &mut app,
            PipelineProgress::Ready(Box::new(empty_result())),
            true,
            0,
        );
        app.poll_audio_to_midi(0.0);
        assert!(!app.audio_to_midi.is_running());
        assert_eq!(
            app.project.tracks.len(),
            before,
            "cancelled import not applied"
        );
        assert!(app.audio_to_midi.error.is_none(), "cancel is not an error");
    }

    #[test]
    fn cancellable_progress_events_are_ignored_after_cancel() {
        let mut app = DawApp::new();
        fake_job(&mut app, PipelineProgress::SeparatingStems(0.5), true, 0);
        app.poll_audio_to_midi(0.0);
        assert!(app.audio_to_midi.is_running(), "progress is not terminal");
        assert!(
            app.audio_to_midi.stage.is_empty(),
            "stage must not overwrite Cancelling…: {:?}",
            app.audio_to_midi.stage
        );
    }

    #[test]
    fn track_limit_is_rejected_before_the_pipeline_runs() {
        let mut app = DawApp::new();
        while app.project.add_track("filler").is_some() {}
        app.audio_to_midi.set_file_path(PathBuf::from("beat.wav"));
        app.audio_to_midi.replace_existing = false;
        app.start_audio_to_midi_import(0.0);
        assert!(!app.audio_to_midi.is_running(), "no worker started");
        let error = app.audio_to_midi.error.clone().expect("preflight error");
        assert!(error.contains("Not enough track slots"), "{error}");
    }

    #[cfg(feature = "youtube")]
    #[test]
    fn invalid_youtube_url_fails_fast_and_deterministically() {
        let mut app = DawApp::new();
        app.audio_to_midi.open = true;
        app.audio_to_midi.url = "ftp://example.com/x".to_owned();
        app.start_audio_to_midi_import(0.0);
        wait_for_pipeline(&mut app, 2);
        let error = app.audio_to_midi.error.clone().expect("panel error");
        assert!(error.contains("not a URL"), "{error}");
    }

    #[cfg(feature = "youtube")]
    #[test]
    fn youtube_without_yt_dlp_surfaces_an_actionable_error() {
        if daw_transcribe::ingest::find_executable("yt-dlp").is_some() {
            // With yt-dlp installed this would attempt a real download;
            // the missing-tool path is covered where the tool is absent.
            return;
        }
        let mut app = DawApp::new();
        app.audio_to_midi.open = true;
        app.audio_to_midi.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned();
        app.start_audio_to_midi_import(0.0);
        wait_for_pipeline(&mut app, 5);
        let error = app
            .audio_to_midi
            .error
            .clone()
            .expect("panel shows the failure");
        assert!(error.contains("yt-dlp"), "{error}");
        assert!(error.contains("install"), "{error}");
    }

    #[test]
    fn rejected_audio_to_midi_import_keeps_project_engine_and_review() {
        use crate::edit::tests::{attach_engine, dense_app, engine_ids, project_ids};
        let mut app = dense_app(70_000);
        let mut engine = attach_engine(&mut app);
        let before = app.project.clone();
        let mut result = empty_result();
        result.bpm = Some(120.0);
        result.duration_secs = 8.0;
        let notes: Vec<daw_transcribe::TranscribedNote> = (0..70_000)
            .map(|i| daw_transcribe::TranscribedNote {
                pitch: 21 + (i % 88) as u8,
                velocity: 90,
                start_secs: f64::from(i) * 0.0001,
                end_secs: f64::from(i) * 0.0001 + 0.05,
                confidence: None,
                pitch_bend: None,
            })
            .collect();
        result.stems = vec![daw_transcribe::StemTranscription {
            kind: MidiStemKind::Piano,
            name: "Piano".to_owned(),
            role: InstrumentRole::classify(MidiStemKind::Piano, &Default::default()),
            gm_program: 0,
            is_drum: false,
            profile: Default::default(),
            notes,
            control_events: Vec::new(),
            audio_stem_path: None,
            extracted_drum_kit: None,
        }];
        app.audio_to_midi.replace_existing = false;
        app.audio_to_midi.review = Some(PendingReview {
            choices: vec![InstrumentChoice::BuiltIn(result.stems[0].role)],
            enabled: vec![true],
            result,
            _staging: None,
        });
        app.commit_reviewed_import(0.0);
        assert!(app.edits.last_edit_rejected());
        assert!(!daw_core::unsaved_change(&before, &app.project));
        assert_eq!(engine_ids(&mut engine), project_ids(&app));
        assert!(app.audio_to_midi.review.is_some(), "review kept to adjust");
        assert_eq!(app.edits.undo_len(), 0);
    }

    #[test]
    fn abandoning_a_running_job_keeps_staging_until_the_worker_exits() {
        let mut app = DawApp::new();
        let (tx, rx) = std::sync::mpsc::channel::<PipelineProgress>();
        let staging = tempfile::tempdir().unwrap();
        let root = staging.path().to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        app.audio_to_midi.job = Some(AudioToMidiJob {
            progress: rx,
            cancel: Arc::clone(&cancel),
            cancel_requested: false,
            project_generation: app.doc.generation,
            staging: Some(staging),
        });
        // A "worker" still writing stems when the panel is abandoned.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let stems = root.join("stems");
        let worker = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            std::fs::create_dir_all(&stems).unwrap();
            std::fs::write(stems.join("drums.wav"), b"late write").unwrap();
            let _ = tx.send(PipelineProgress::Cancelled);
            // `tx` drops here: the worker thread is done.
        });
        app.audio_to_midi.abandon();
        assert!(cancel.load(Ordering::Relaxed), "cancellation requested");
        assert!(root.exists(), "not deleted under the running worker");
        go_tx.send(()).unwrap();
        worker.join().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while root.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !root.exists(),
            "removed once the worker exited, late files included"
        );
    }
}
