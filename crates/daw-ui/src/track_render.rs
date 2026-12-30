//! Background rendering for bounce and freeze.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio, MAX_TRACKS, Project, SignatureMap, TempoMap, Track};
use daw_engine::{ExportConfig, WavFormat, decode_audio_file};
use eframe::egui;
use tempfile::TempPath;

use crate::{
    DawApp, SelectedClip, first_selected_clip, plugin_worker, recording::reserve_render_path,
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum TrackRenderAction {
    Render(u64, TrackRenderMode),
    Unfreeze(u64),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TrackRenderMode {
    Bounce,
    BounceInPlace,
    Freeze,
}

pub(crate) struct TrackRenderJob {
    project_generation: u64,
    source: Track,
    /// Snapshots of every track in the render's audible closure
    /// (tapped track plus transitive bus/send/sidechain dependencies),
    /// so an edit to any of them mid-render discards the stale result.
    dependencies: Vec<Track>,
    tempo: TempoMap,
    signature: SignatureMap,
    mode: TrackRenderMode,
    result: mpsc::Receiver<Result<RenderedTrack, String>>,
}

struct RenderedTrack {
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

const PRE_FADER_FREEZE_HINT: &str = "Cannot freeze a track with a pre-fader send. Use Bounce to New Audio Track to preserve the return.";

/// Returns the selected action from the arrangement or mixer track menu.
pub(crate) fn track_render_menu(
    ui: &mut egui::Ui,
    track: &Track,
    track_count: usize,
) -> Option<TrackRenderAction> {
    if track.is_return() {
        return None;
    }
    ui.separator();
    if track.is_frozen() {
        return ui
            .button("Unfreeze Track")
            .clicked()
            .then_some(TrackRenderAction::Unfreeze(track.id));
    }
    let has_clips = !track.clips.is_empty() || !track.audio_clips.is_empty();
    if ui
        .add_enabled(
            has_clips && track_count < MAX_TRACKS,
            egui::Button::new("Bounce to New Audio Track"),
        )
        .clicked()
    {
        return Some(TrackRenderAction::Render(track.id, TrackRenderMode::Bounce));
    }
    if ui.add_enabled(has_clips, egui::Button::new("Bounce in Place"))
        .on_hover_text("Replace this track’s clips, instrument and inserts with one audio clip. Keeps mixer settings and routing. Undo restores the originals.")
        .clicked()
    {
        return Some(TrackRenderAction::Render(track.id, TrackRenderMode::BounceInPlace));
    }
    let can_freeze = !needs_pre_fader_print(track);
    let freeze = ui.add_enabled(has_clips && can_freeze, egui::Button::new("Freeze Track"));
    let freeze = if can_freeze {
        freeze
    } else {
        freeze.on_disabled_hover_text(PRE_FADER_FREEZE_HINT)
    };
    freeze
        .clicked()
        .then_some(TrackRenderAction::Render(track.id, TrackRenderMode::Freeze))
}

impl DawApp {
    /// Returns true when the request immediately changed the project.
    pub(super) fn request_track_render(&mut self, action: TrackRenderAction, ui_time: f64) -> bool {
        let (track_id, mode) = match action {
            TrackRenderAction::Unfreeze(id) => {
                if let Some(track) = self.project.track_mut(id)
                    && track.frozen.take().is_some()
                {
                    self.selected_track_id = Some(id);
                    self.selected_clip = first_selected_clip(&self.project, Some(id));
                    self.sync_project_to_engine(false, Some(ui_time));
                    self.set_status("Track unfrozen", false, ui_time);
                    return true;
                }
                return false;
            }
            TrackRenderAction::Render(id, mode) => (id, mode),
        };

        if self.track_render.is_some() {
            self.set_status("A track render is already running", true, ui_time);
            return false;
        }
        if self.recording.protects_track(track_id) {
            self.set_status("Stop recording before rendering this track", true, ui_time);
            return false;
        }
        if !self.project.track(track_id).is_some_and(|track| {
            track.accepts_clips() && (!track.clips.is_empty() || !track.audio_clips.is_empty())
        }) || (matches!(mode, TrackRenderMode::Bounce)
            && self.project.tracks.len() >= MAX_TRACKS)
        {
            return false;
        }

        // Frozen files are post-fader; the frozen strip deliberately bypasses
        // its live fader. It cannot recover a distinct pre-fader signal from
        // that stereo file (e.g. fader down, wet return audible).
        if matches!(mode, TrackRenderMode::Freeze)
            && self
                .project
                .track(track_id)
                .is_some_and(needs_pre_fader_print)
        {
            self.set_status(PRE_FADER_FREEZE_HINT, true, ui_time);
            return false;
        }
        self.flush_midi_learn_gesture();
        let ids = daw_engine::export::audible_dependency_ids(&self.project, &[track_id]);
        if !self.capture_track_states(&ids) {
            return false;
        }
        let project = self.project.clone();
        let source = project.track(track_id).expect("checked track").clone();
        let origin = self.doc.path.clone();
        let config = track_render_config(
            self.audio
                .host
                .as_ref()
                .map_or(48_000, |host| host.sample_rate),
        );
        let dependencies = render_dependencies(&project, &ids);
        let (send, result) = mpsc::channel();
        self.track_render = Some(TrackRenderJob {
            project_generation: self.doc.generation,
            source,
            dependencies,
            tempo: project.tempo_map(),
            signature: project.signature_map(),
            mode,
            result,
        });
        std::thread::spawn(move || {
            let _ = send.send(render_track(project, track_id, origin, config, mode));
        });
        self.set_status("Rendering track…", false, ui_time);
        false
    }

    pub(super) fn poll_track_render(&mut self, ui_time: f64) {
        let Some(job) = &self.track_render else {
            return;
        };
        let rendered = match job.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("The render worker stopped".to_owned()),
        };
        let job = self.track_render.take().expect("checked render job");
        let render = match rendered {
            Ok(render) => render,
            Err(error) => {
                self.set_status(format!("Track render failed: {error}"), true, ui_time);
                return;
            }
        };
        if job.project_generation != self.doc.generation {
            return;
        }
        let track_id = job.source.id;
        let ids = daw_engine::export::audible_dependency_ids(&self.project, &[track_id]);
        if !self.capture_track_states(&ids) {
            return;
        }
        if self.project.track(track_id) != Some(&job.source)
            || ids.len() != job.dependencies.len()
            || job.dependencies.iter().any(|dependency| {
                !ids.contains(&dependency.id)
                    || self.project.track(dependency.id) != Some(dependency)
            })
            || self.project.tempo_map() != job.tempo
            || self.project.signature_map() != job.signature
            || self.recording.protects_track(track_id)
        {
            self.set_status(
                "The track changed during rendering. Render it again.",
                true,
                ui_time,
            );
            return;
        }
        if matches!(job.mode, TrackRenderMode::Bounce) && self.project.tracks.len() >= MAX_TRACKS {
            self.set_status("No room for the bounced track", true, ui_time);
            return;
        }
        let path = match render.file.keep() {
            Ok(path) => path,
            Err(error) => {
                self.set_status(
                    format!("Could not keep the rendered audio: {error}"),
                    true,
                    ui_time,
                );
                return;
            }
        };
        if self.edits.dragging() {
            self.edits.end_drag(&self.project);
        }
        let before = self.project.clone();
        let duration = render.audio.duration_secs();
        let mut length = job.tempo.seconds_to_tick(duration).max(1);
        if job.tempo.tick_to_seconds(length) < duration {
            length = length.saturating_add(1);
        }
        let reference = path.to_string_lossy().into_owned();
        let name = &job.source.name;

        match job.mode {
            TrackRenderMode::Freeze => {
                let clip_id = self.project.allocate_id();
                let track = self.project.track_mut(track_id).expect("checked track");
                if std::mem::take(&mut track.armed) {
                    self.recording.disarmed_by_render = Some((self.doc.generation, track_id));
                }
                track.frozen = Some(AudioClip {
                    id: clip_id,
                    name: format!("{name} Frozen"),
                    file_path: reference,
                    start_tick: 0,
                    length_ticks: length,
                    recording_gaps: Vec::new(),
                    recording_errors: 0,
                    unwarped_take_window: None,
                    source_window_secs: Some(duration),
                    // The render stands in for tick-based MIDI/plug-in content,
                    // so it must stay on the grid when the tempo changes later
                    // (stretched like any tempo-following clip) instead of
                    // keeping its seconds and drifting against the other tracks.
                    follow_tempo: true,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    fade_in_offset_ticks: 0,
                    fade_out_offset_ticks: 0,
                    fade_in_sliced: false,
                    fade_out_sliced: false,
                    fade_in_curve: daw_core::FadeCurve::EqualPower,
                    fade_out_curve: daw_core::FadeCurve::EqualPower,
                    looped: false,
                    loop_length_ticks: None,
                    takes: Vec::new(),
                    active_take: 0,
                    muted: false,
                    color: None,
                    warp_markers: Vec::new(),
                    pitch_semitones: 0,
                    detune_cents: 0.0,
                    stretch_mode: daw_core::StretchMode::Spectral,
                });
                self.timeline.selection.retain(|&(id, _)| id != track_id);
                if self.selected_track_id == Some(track_id) {
                    self.selected_clip = None;
                }
                self.set_status(format!("Froze “{name}”"), false, ui_time);
            }
            TrackRenderMode::BounceInPlace => {
                use daw_core::MidiLearnTarget;
                let track = self.project.track_mut(track_id).expect("checked track");
                track.clips.clear();
                track.audio_clips.clear();
                if std::mem::take(&mut track.armed) {
                    self.recording.disarmed_by_render = Some((self.doc.generation, track_id));
                }
                // Both filters are in the rendered audio now.
                track.filter.enabled = false;
                track.filter.high_pass = false;
                track.clap_instrument = None;
                track.clap_effects.clear();
                track.legacy_clap_effect = None;
                track.note_fx.clear();
                track.param_automation.clear();
                track.modulators.clear();
                self.project.midi_mappings.retain(|mapping| {
                    !matches!(
                        mapping.target,
                        MidiLearnTarget::ClapParam {track_id: id, ..}
                        | MidiLearnTarget::TrackMacro {track_id: id, ..} if id == track_id
                    )
                });
                let clip = self
                    .project
                    .add_audio_clip(track_id, format!("{name} Bounce"), reference, 0, length)
                    .expect("checked track accepts audio");
                self.project
                    .audio_clip_mut(track_id, clip)
                    .unwrap()
                    .source_window_secs = Some(duration);
                self.selected_track_id = Some(track_id);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                self.timeline.selection = vec![(track_id, SelectedClip::Audio(clip))];
                self.set_status(format!("Bounced “{name}” in place"), false, ui_time);
            }
            TrackRenderMode::Bounce => {
                let index = self
                    .project
                    .tracks
                    .iter()
                    .position(|t| t.id == track_id)
                    .unwrap();
                let new_name = format!("{name} Audio");
                let id = self
                    .project
                    .add_track(&new_name)
                    .expect("checked track capacity");
                let track = self.project.track_mut(id).expect("new track");
                if needs_pre_fader_print(&job.source) {
                    // The print ends at the send tap. Reapply the fader and pan
                    // here, so pre- and post-fader listeners hear their own mix.
                    track.volume = job.source.volume;
                    track.pan = job.source.pan;
                    track.vca = job.source.vca;
                    track
                        .volume_automation
                        .clone_from(&job.source.volume_automation);
                    track.pan_automation.clone_from(&job.source.pan_automation);
                } else {
                    // A normal post-fader print already includes the source's pan.
                    track.volume = std::f32::consts::SQRT_2;
                }
                track.hardware_output = job.source.hardware_output;
                if track.hardware_output.is_none() {
                    track.output_bus = job.source.output_bus;
                }
                track.sends.clone_from(&job.source.sends);
                track
                    .send_automation
                    .clone_from(&job.source.send_automation);
                track.solo = job.source.solo;
                let clip = self
                    .project
                    .add_audio_clip(id, new_name, reference, 0, length)
                    .expect("new track accepts audio");
                if let Some(clip) = self.project.audio_clip_mut(id, clip) {
                    clip.source_window_secs = Some(duration);
                }
                self.project.move_track(id, index + 1);
                let source = self.project.track_mut(track_id).expect("checked track");
                source.muted = true;
                source.solo = false;
                if !job.source.muted {
                    follow_bounced_detector(&mut self.project, track_id, id);
                }
                self.selected_track_id = Some(id);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                self.timeline.selection = vec![(id, SelectedClip::Audio(clip))];
                self.set_status(format!("Bounced “{name}” to audio"), false, ui_time);
            }
        }
        self.audio_cache.insert(path.clone(), render.audio);
        if !self.commit_edit(&before, crate::edit::Sync::TRACKS) && self.edits.last_edit_rejected()
        {
            // Rejected: nothing references the render; do not leave it behind.
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Snapshots every track in `track_id`'s audible closure (the track plus
/// its transitive bus/send/sidechain dependencies) so a finished render
/// can be discarded if any of them changed while it ran.
fn render_dependencies(project: &Project, ids: &[u64]) -> Vec<Track> {
    ids.iter()
        .copied()
        .filter_map(|id| project.track(id).cloned())
        .collect()
}

/// Bounce-to-new mutes the original strip. Downstream detectors must follow
/// the replacement's post-fader signal; unlike an output bus, their link lives
/// on the *consumer*. Keep the old strip intact so Undo recovers its routing.
fn follow_bounced_detector(project: &mut Project, old: u64, new: u64) {
    let retarget = |cfg: &mut daw_core::ClapPluginConfig| {
        if cfg.sidechain_track_id == Some(old) {
            cfg.sidechain_track_id = Some(new);
        }
    };
    for cfg in &mut project.master_effects {
        retarget(cfg);
    }
    for track in &mut project.tracks {
        if track.id == old || track.id == new {
            continue;
        }
        // Tracks are copy-on-write: don't clone unrelated recorded clips.
        if track
            .clap_effects
            .iter()
            .any(|cfg| cfg.sidechain_track_id == Some(old))
        {
            track.clap_effects.iter_mut().for_each(retarget);
        }
        let follows_old = |m: &daw_core::TrackModulator| {
            matches!(
                m.source,
                daw_core::ModSource::EnvFollower { source_track_id: Some(id), .. } if id == old
            )
        };
        if track.modulators.iter().any(follows_old) {
            for m in &mut track.modulators {
                if let daw_core::ModSource::EnvFollower {
                    source_track_id, ..
                } = &mut m.source
                    && *source_track_id == Some(old)
                {
                    *source_track_id = Some(new);
                }
            }
        }
    }
}

// A post-fader stereo file cannot reconstruct a pre-fader return, especially
// when the source fader is closed or pan has removed one channel.
fn needs_pre_fader_print(track: &Track) -> bool {
    track.sends.iter().any(|send| send.pre_fader)
}

fn prepare_render_snapshot(project: &mut Project, track_id: u64, mode: TrackRenderMode) {
    let track = project.track_mut(track_id).expect("checked snapshot");
    let in_place = matches!(mode, TrackRenderMode::BounceInPlace);
    if in_place || (matches!(mode, TrackRenderMode::Bounce) && needs_pre_fader_print(track)) {
        // A stem is taken post-pan. Unity stereo here exposes the pre-fader tap.
        track.volume = std::f32::consts::SQRT_2;
        track.pan = 0.0;
        // VCA gain is downstream of the pre-fader send. Keep it live on
        // the replacement strip, rather than baking it into the wet signal.
        track.vca = None;
        track.volume_automation = Default::default();
        track.pan_automation = Default::default();
    }
    if in_place {
        // In place the utility stage stays on the original track. On a new
        // audio track it is already printed upstream of the send tap.
        track.input_trim_db = 0.0;
        track.phase_invert = false;
        track.stereo_width = 1.0;
    }
}

fn render_track(
    mut project: Project,
    track_id: u64,
    origin: Option<PathBuf>,
    config: ExportConfig,
    mode: TrackRenderMode,
) -> Result<RenderedTrack, String> {
    prepare_render_snapshot(&mut project, track_id, mode);
    let name = &project.track(track_id).expect("checked snapshot").name;
    let kind = match mode {
        TrackRenderMode::Bounce | TrackRenderMode::BounceInPlace => "Bounce",
        TrackRenderMode::Freeze => "Freeze",
    };
    let file =
        reserve_render_path(origin.as_deref(), name, kind).map_err(|error| error.to_string())?;
    plugin_worker::render_track(project, file.to_path_buf(), origin, config, track_id)
        .map_err(|e| e.to_string())?;
    let audio = decode_audio_file(&file).map_err(|e| e.to_string())?;
    Ok(RenderedTrack { file, audio })
}

/// Offline render settings for Freeze and Bounce in Place. Plug-in tails
/// are included automatically (a delay at high feedback or a long reverb
/// reports many seconds; the engine extends to the longer of the configured
/// 1.5 s and the reported tails, capped at `MAX_AUTO_TAIL_SECS`), the same
/// rule the export dialog offers, so a frozen track never stops ringing
/// earlier than the live one.
fn track_render_config(sample_rate: u32) -> ExportConfig {
    ExportConfig {
        sample_rate,
        format: WavFormat::Float32,
        auto_plugin_tail: true,
        ..ExportConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_plugin_blocks_only_renders_that_depend_on_it() {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let tapped = app.project.tracks[0].id;
        let key = app.project.add_track("Key").unwrap();
        let cfg = daw_core::ClapPluginConfig {
            plugin_id: "test.instrument".into(),
            ..Default::default()
        };
        app.project.track_mut(key).unwrap().clap_instrument = Some(cfg.clone());
        app.clap.mounted.insert(
            (key, daw_engine::clap_host::ClapPluginRole::Instrument),
            crate::MountedClapRecord {
                instance_id: 700,
                config: cfg,
                initial_state: None,
            },
        );
        assert!(app.capture_track_states(&[tapped]));
        app.project.track_mut(tapped).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            sidechain_track_id: Some(key),
            ..Default::default()
        }];
        for mode in [
            TrackRenderMode::Freeze,
            TrackRenderMode::Bounce,
            TrackRenderMode::BounceInPlace,
        ] {
            app.request_track_render(TrackRenderAction::Render(tapped, mode), 0.0);
            assert!(app.track_render.is_none());
            assert!(
                app.clap
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("test.instrument")
            );
            assert!(app.edits.is_dirty());
        }
    }

    #[test]
    fn freeze_result_is_discarded_when_sidechain_source_changes() {
        // The tapped track's sidechain compressor bakes the source
        // track's signal into the render. Editing only that source track
        // while the render runs must discard the stale freeze instead of
        // applying audio ducked to the pre-edit signal.
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let tapped_id = app.project.tracks[0].id;
        let sidechain_id = app.project.add_track("Kick").unwrap();
        app.project.track_mut(tapped_id).unwrap().clap_effects = vec![daw_core::ClapPluginConfig {
            sidechain_track_id: Some(sidechain_id),
            ..Default::default()
        }];
        let source = daw_core::Track::clone(app.project.track(tapped_id).unwrap());

        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .into_temp_path();
        let audio = Arc::new(DecodedAudio::from_channels(
            8_000,
            vec![0.0; 16],
            vec![0.0; 16],
            Vec::new(),
        ));
        let dependencies = render_dependencies(
            &app.project,
            &daw_engine::export::audible_dependency_ids(&app.project, &[tapped_id]),
        );
        assert!(
            dependencies.iter().any(|track| track.id == sidechain_id),
            "sidechain source is part of the tapped render's closure"
        );
        let (sender, result) = mpsc::channel();
        sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
        app.track_render = Some(TrackRenderJob {
            project_generation: app.doc.generation,
            source,
            dependencies,
            tempo: app.project.tempo_map(),
            signature: app.project.signature_map(),
            mode: TrackRenderMode::Freeze,
            result,
        });

        // Edit only the sidechain source while the render is in flight.
        app.project.track_mut(sidechain_id).unwrap().volume = 0.123;
        app.poll_track_render(1.0);

        assert!(
            app.project.track(tapped_id).unwrap().frozen.is_none(),
            "stale freeze (sidechain source changed) must be discarded"
        );
    }

    #[test]
    fn bounce_to_new_preserves_detector_routes_and_their_history() {
        let dir = tempfile::tempdir().unwrap();
        for originally_muted in [false, true] {
            let mut app = DawApp::new();
            app.project = Project::demo_4bar();
            let key = app.project.tracks[0].id;
            let bed = app.project.add_track("Bed").unwrap();
            let other = app.project.add_track("Other key").unwrap();
            app.project.track_mut(key).unwrap().muted = originally_muted;
            let compressor = |id| daw_core::ClapPluginConfig {
                bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.into(),
                plugin_id: daw_plugins::COMPRESSOR_ID.into(),
                plugin_name: "Compressor".into(),
                sidechain_track_id: Some(id),
                ..Default::default()
            };
            let follower = |source_track_id| daw_core::TrackModulator {
                source: daw_core::ModSource::EnvFollower {
                    source_track_id,
                    attack_ms: 5.0,
                    release_ms: 50.0,
                },
                targets: vec![],
            };
            let track = app.project.track_mut(bed).unwrap();
            track.clap_effects = vec![compressor(key), compressor(other)];
            track.modulators = vec![follower(Some(key)), follower(Some(other)), follower(None)];
            app.project.master_effects = vec![compressor(key), compressor(other)];
            let check = |project: &Project, expected| {
                let tr = project.track(bed).unwrap();
                assert_eq!(tr.clap_effects[0].sidechain_track_id, Some(expected));
                assert_eq!(tr.clap_effects[1].sidechain_track_id, Some(other));
                assert_eq!(project.master_effects[0].sidechain_track_id, Some(expected));
                assert_eq!(project.master_effects[1].sidechain_track_id, Some(other));
                assert_eq!(
                    tr.modulators,
                    [
                        follower(Some(expected)),
                        follower(Some(other)),
                        follower(None)
                    ]
                );
            };
            let source = app.project.track(key).unwrap().clone();
            let dependencies = render_dependencies(
                &app.project,
                &daw_engine::export::audible_dependency_ids(&app.project, &[key]),
            );
            let file = tempfile::NamedTempFile::new_in(dir.path())
                .unwrap()
                .into_temp_path();
            let audio = Arc::new(DecodedAudio::from_channels(
                8_000,
                vec![0.0; 16],
                vec![0.0; 16],
                Vec::new(),
            ));
            let (sender, result) = mpsc::channel();
            sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
            app.track_render = Some(TrackRenderJob {
                project_generation: app.doc.generation,
                source,
                dependencies,
                tempo: app.project.tempo_map(),
                signature: app.project.signature_map(),
                mode: TrackRenderMode::Bounce,
                result,
            });
            app.poll_track_render(1.0);
            let printed = app.selected_track_id.unwrap();
            assert_ne!(printed, key);
            assert!(app.project.track(key).unwrap().muted);
            let expected = if originally_muted { key } else { printed };
            check(&app.project, expected);
            let saved: Project =
                serde_json::from_str(&app.project.to_json_pretty().unwrap()).unwrap();
            check(&saved, expected);
            assert!(app.perform_undo(2.0));
            assert!(app.project.track(printed).is_none());
            check(&app.project, key);
            assert!(app.perform_redo(3.0));
            check(&app.project, expected);
        }
    }

    #[test]
    fn bounce_preserves_mixed_send_taps_and_automation() {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let source_id = app.project.tracks[0].id;
        let pre = app.project.add_return_track("Headphones").unwrap();
        let post = app.project.add_return_track("Room").unwrap();
        {
            let track = app.project.track_mut(source_id).unwrap();
            track.volume = 0.18;
            track.pan = 0.7;
            track.volume_automation.enabled = true;
            track.volume_automation.insert_point(0, 0.2);
            track.pan_automation.insert_point(480, -0.8);
            track.set_send(pre, 0.9);
            track.sends[0].pre_fader = true;
            track.set_send(post, 0.3);
            track.send_automation.push(daw_core::SendLane {
                return_id: post,
                lane: track.volume_automation.clone(),
            });
        }
        let source = app.project.track(source_id).unwrap().clone();
        let dependencies = render_dependencies(
            &app.project,
            &daw_engine::export::audible_dependency_ids(&app.project, &[source_id]),
        );
        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .into_temp_path();
        let audio = Arc::new(DecodedAudio::from_channels(
            8_000,
            vec![0.0; 16],
            vec![0.0; 16],
            Vec::new(),
        ));
        let (sender, result) = mpsc::channel();
        sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
        app.track_render = Some(TrackRenderJob {
            project_generation: app.doc.generation,
            source,
            dependencies,
            tempo: app.project.tempo_map(),
            signature: app.project.signature_map(),
            mode: TrackRenderMode::Bounce,
            result,
        });
        app.poll_track_render(1.0);
        let bounced = app
            .project
            .tracks
            .iter()
            .find(|t| t.id != source_id && t.sends.len() == 2)
            .expect("bounced track exists");
        assert_eq!(bounced.sends.len(), 2);
        let old = app.project.track(source_id).unwrap();
        assert_eq!(bounced.sends, old.sends);
        assert_eq!(bounced.send_automation, old.send_automation);
        assert_eq!((bounced.volume, bounced.pan), (old.volume, old.pan));
        assert_eq!(bounced.volume_automation, old.volume_automation);
        assert_eq!(bounced.pan_automation, old.pan_automation);
    }

    #[test]
    fn bounce_to_new_track_preserves_wet_only_pre_fader_mix() {
        check_bounced_return("wet", |source, ret| {
            source.volume = 0.0;
            source.pan = -1.0;
            source.set_send(ret, 1.0);
            source.sends[0].pre_fader = true;
        });
    }

    #[test]
    fn bounce_to_new_track_preserves_automation_only_post_fader_return() {
        check_bounced_return("automated", |source, ret| {
            // No knob level: automation alone establishes the route.
            source.volume = 0.78;
            source.pan = 0.33;
            source.volume_automation.enabled = true;
            source.volume_automation.insert_point(0, 0.02);
            source.volume_automation.insert_point(3_840, 0.85);
            let mut lane = daw_core::AutomationLane {
                enabled: true,
                ..Default::default()
            };
            lane.insert_point(0, 0.0);
            lane.insert_point(1_920, 0.9);
            lane.insert_point(3_840, 0.03);
            source.send_automation.push(daw_core::SendLane {
                return_id: ret,
                lane,
            });
        });
    }

    #[test]
    fn freeze_with_wet_pre_fader_send_refuses_without_changing_audio() {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let id = app.project.tracks[0].id;
        let ret = app.project.add_return_track("Wet").unwrap();
        let source = app.project.track_mut(id).unwrap();
        source.volume = 0.0;
        source.set_send(ret, 1.0);
        source.sends[0].pre_fader = true;
        let before = app.project.clone();
        assert!(
            !app.request_track_render(TrackRenderAction::Render(id, TrackRenderMode::Freeze), 0.0)
        );
        assert!(app.track_render.is_none());
        assert_eq!(app.project, before);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|s| s.contains("pre-fader send"))
        );
    }

    #[test]
    fn freeze_keeps_post_fader_send_automation_live() {
        check_bounce_mix("freeze-send", TrackRenderMode::Freeze, |source, ret| {
            let mut lane = daw_core::AutomationLane {
                enabled: true,
                ..Default::default()
            };
            lane.insert_point(0, 0.8);
            lane.insert_point(1920, 0.0);
            lane.insert_point(3840, 0.6);
            // No static send entry: the envelope alone opens this return.
            source.send_automation.push(daw_core::SendLane {
                return_id: ret,
                lane,
            });
            source.volume_automation.enabled = true;
            source.volume_automation.insert_point(0, 0.72);
            source.volume_automation.insert_point(2880, 0.35);
            source.pan_automation.enabled = true;
            source.pan_automation.insert_point(0, -0.2);
        });
    }

    #[test]
    fn bounce_in_place_keeps_vca_gain_exactly_once() {
        check_bounce_mix("vca", TrackRenderMode::BounceInPlace, |source, ret| {
            source.set_send(ret, 1.0);
        });
    }

    #[test]
    fn bounce_to_new_keeps_pre_fader_send_independent_of_vca_gain() {
        // The VCA fader, unlike its mute button, must not reduce the pre-fader tap.
        // Compare the independently rendered wet return on both sides of Bounce.
        for (name, gain, pre) in [
            ("pre-vca-closed", 0.0, true),
            ("pre-vca-partial", 0.43, true),
            ("pre-vca-unity", 1.0, true),
            ("post-vca-partial", 0.43, false),
        ] {
            check_bounce_mix_with_vca(name, TrackRenderMode::Bounce, Some(gain), |src, ret| {
                src.volume = 0.68;
                src.pan = -0.24;
                src.set_send(ret, 0.88);
                src.sends[0].pre_fader = pre;
            });
        }
    }

    fn check_bounced_return(case: &str, setup: impl FnOnce(&mut Track, u64)) {
        check_bounce_mix(case, TrackRenderMode::Bounce, setup);
    }

    fn check_bounce_mix(case: &str, mode: TrackRenderMode, setup: impl FnOnce(&mut Track, u64)) {
        let vca_gain = matches!(mode, TrackRenderMode::BounceInPlace).then_some(0.5);
        check_bounce_mix_with_vca(case, mode, vca_gain, setup);
    }

    fn check_bounce_mix_with_vca(
        case: &str,
        mode: TrackRenderMode,
        vca_gain: Option<f32>,
        setup: impl FnOnce(&mut Track, u64),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let id = app.project.tracks[0].id;
        let ret = app.project.add_return_track("Wet").unwrap();
        setup(app.project.track_mut(id).unwrap(), ret);
        if let Some(gain) = vca_gain {
            let vca = app.project.add_vca_track("Bus fader").unwrap();
            assert!(app.project.set_track_vca(id, Some(vca)));
            app.project.track_mut(vca).unwrap().volume = gain;
        }
        let proof =
            std::env::var_os("OVERDAW_BOUNCE_PROOF_DIR").map(|p| PathBuf::from(p).join(case));
        if let Some(proof) = &proof {
            std::fs::create_dir_all(proof).unwrap();
            std::fs::write(
                proof.join("Wet return.overdaw.json"),
                app.project.to_json_pretty().unwrap(),
            )
            .unwrap();
        }
        let cfg = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            range: daw_engine::ExportRange::LoopRegion,
            tail_secs: 0.0,
            ..Default::default()
        };
        let render_return = |project: &Project, name: &str| {
            let path = dir.path().join(name);
            daw_engine::export_tracks_to_wav(project, &path, cfg, Default::default(), &[ret])
                .unwrap();
            let audio = decode_audio_file(&path).unwrap();
            if let Some(folder) = &proof {
                std::fs::copy(&path, folder.join(name)).unwrap();
            }
            audio
        };
        let before = render_return(&app.project, "return-before.wav");
        let source = app.project.track(id).unwrap().clone();
        let mut snapshot = app.project.clone();
        prepare_render_snapshot(&mut snapshot, id, mode);
        let file = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .into_temp_path();
        daw_engine::export_tracks_to_wav(
            &snapshot,
            &file,
            track_render_config(cfg.sample_rate),
            daw_engine::ExportOptions {
                overwrite: true,
                ..Default::default()
            },
            &[id],
        )
        .unwrap();
        let audio = decode_audio_file(&file).unwrap();
        let dependencies = render_dependencies(
            &app.project,
            &daw_engine::export::audible_dependency_ids(&app.project, &[id]),
        );
        let (sender, result) = mpsc::channel();
        sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
        app.track_render = Some(TrackRenderJob {
            project_generation: app.doc.generation,
            source,
            dependencies,
            tempo: app.project.tempo_map(),
            signature: app.project.signature_map(),
            mode,
            result,
        });
        app.poll_track_render(1.0);
        assert_eq!(
            app.project.track(id).unwrap().muted,
            matches!(mode, TrackRenderMode::Bounce)
        );
        let after = render_return(&app.project, "return-after.wav");
        for (a, b) in [
            (before.left_slice(), after.left_slice()),
            (before.right_slice(), after.right_slice()),
        ] {
            assert_eq!(a.len(), b.len());
            assert!(
                a.iter().any(|x| x.abs() > 0.01),
                "reference must be audible"
            );
            // New audio clips have a tiny anti-click fade on the opening edge.
            // Compare both channels over the rest of the complete four bars.
            let error = a[64..]
                .iter()
                .zip(&b[64..])
                .map(|(x, y)| (x - y).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                error < 1e-5,
                "{case}: post-bounce return differs by {error}"
            );
        }
        // The return above is upstream of the fader, so it cannot detect a
        // replacement whose direct (dry) path no longer follows the VCA.
        let original = app.project.track(id).unwrap();
        if matches!(mode, TrackRenderMode::Bounce) && needs_pre_fader_print(original) {
            let printed = app.project.track(app.selected_track_id.unwrap()).unwrap();
            assert_eq!(printed.vca, original.vca, "{case}: lost the live VCA");
        }
    }

    /// Rendered-audio check: a delay tail longer than the fixed 1.5 s
    /// export tail survives a freeze render.
    #[test]
    fn freeze_render_keeps_plugin_tails_past_the_fixed_tail() {
        const SR: u32 = 8_000;
        let mut project = Project::demo_4bar();
        let track_id = project.tracks[0].id;
        // A long feedback delay rings for several seconds.
        project.tracks[0].clap_effects = vec![daw_core::ClapPluginConfig {
            bundle_path: daw_engine::clap_host::BUILTIN_BUNDLE_PATH.to_owned(),
            plugin_id: "org.overdaw.delay".to_owned(),
            plugin_name: "OverDAW Delay".to_owned(),
            ..Default::default()
        }];
        let dir = tempfile::tempdir().unwrap();
        let render = |config: ExportConfig, name: &str| {
            let path = dir.path().join(name);
            let summary = daw_engine::export_tracks_to_wav(
                &project,
                &path,
                config,
                daw_engine::ExportOptions {
                    overwrite: true,
                    ..Default::default()
                },
                &[track_id],
            )
            .unwrap();
            let samples: Vec<f32> = hound::WavReader::open(&path)
                .unwrap()
                .samples::<f32>()
                .map(Result::unwrap)
                .collect();
            (summary, samples)
        };
        let fixed = ExportConfig {
            auto_plugin_tail: false,
            ..track_render_config(SR)
        };
        let (fixed_summary, _) = render(fixed, "fixed.wav");
        let (frozen_summary, samples) = render(track_render_config(SR), "frozen.wav");
        assert!(
            frozen_summary.frames_written > fixed_summary.frames_written,
            "freeze extends past the fixed 1.5 s tail"
        );
        // Audible echoes after the point the old fixed tail cut off.
        let cut = fixed_summary.frames_written as usize * 2;
        let after_cut = samples[cut..]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            after_cut > 1e-4,
            "tail beyond 1.5 s was rendered ({after_cut})"
        );
    }

    #[test]
    fn in_place_render_keeps_the_mixer_out_of_the_file() {
        let mut project = Project::demo_4bar();
        let track = &mut project.tracks[0];
        let id = track.id;
        track.volume = 0.0;
        track.pan = -1.0;
        track.phase_invert = true;
        track.input_trim_db = -6.0;
        track.stereo_width = 0.0;
        track.filter.enabled = true;
        prepare_render_snapshot(&mut project, id, TrackRenderMode::BounceInPlace);
        let track = project.track(id).unwrap();
        assert_eq!(track.volume, std::f32::consts::SQRT_2);
        assert_eq!(track.pan, 0.0);
        assert!(!track.phase_invert);
        assert_eq!(track.input_trim_db, 0.0);
        assert_eq!(track.stereo_width, 1.0);
        assert!(track.filter.enabled);
    }

    #[test]
    fn freeze_and_bounce_commit_rendered_media_and_are_undoable() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let track_count = app.project.tracks.len();
        app.project.tracks[0].hardware_output = Some(1);
        app.project.tracks[0].filter.high_pass = true;
        let source = daw_core::Track::clone(&app.project.tracks[0]);
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            ..Default::default()
        };

        for mode in [
            TrackRenderMode::Freeze,
            TrackRenderMode::Bounce,
            TrackRenderMode::BounceInPlace,
        ] {
            let file = tempfile::NamedTempFile::new_in(dir.path())
                .unwrap()
                .into_temp_path();
            let mut snapshot = app.project.clone();
            prepare_render_snapshot(&mut snapshot, source.id, mode);
            daw_engine::export_tracks_to_wav(
                &snapshot,
                &file,
                config,
                daw_engine::ExportOptions {
                    overwrite: true,
                    ..Default::default()
                },
                &[source.id],
            )
            .unwrap();
            let audio = decode_audio_file(&file).unwrap();
            let dependencies = render_dependencies(
                &app.project,
                &daw_engine::export::audible_dependency_ids(&app.project, &[source.id]),
            );
            let (sender, result) = mpsc::channel();
            sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
            app.track_render = Some(TrackRenderJob {
                project_generation: app.doc.generation,
                source: source.clone(),
                dependencies,
                tempo: app.project.tempo_map(),
                signature: app.project.signature_map(),
                mode,
                result,
            });
            app.poll_track_render(1.0);
            let track = app.project.track(source.id).unwrap();
            match mode {
                TrackRenderMode::Freeze => {
                    let frozen = track.frozen.as_ref().unwrap();
                    let (frozen_follows, frozen_ticks) = (frozen.follow_tempo, frozen.length_ticks);
                    assert!(
                        app.audio_cache
                            .get_cached(frozen.file_path.as_ref())
                            .is_some()
                    );
                    assert_eq!(track.clips, source.clips);
                    assert!(
                        app.project
                            .compile_sequence()
                            .events
                            .iter()
                            .all(|ev| ev.track_id != source.id)
                    );
                    let reloaded: Project =
                        serde_json::from_str(&app.project.to_json_pretty().unwrap()).unwrap();
                    assert_eq!(
                        reloaded.track(source.id).unwrap().frozen.as_ref(),
                        Some(frozen)
                    );
                    assert!(
                        app.project
                            .clip_mut(source.id, source.clips[0].id)
                            .is_none()
                    );
                    // A later tempo change keeps the frozen render on the grid.
                    assert!(frozen_follows);
                    let frozen_clip = app
                        .project
                        .track(source.id)
                        .unwrap()
                        .frozen
                        .clone()
                        .unwrap();
                    // At its own tempo the render plays as-is (no stretch job).
                    assert!(
                        app.audio_cache
                            .pending_tempo_renders(&frozen_clip, &app.project.tempo_map())
                            .is_empty()
                    );
                    let before = app.project.tempo_map();
                    let mut retimed = app.project.clone();
                    retimed.transport.bpm /= 2.0;
                    retimed.retime_audio_for_tempo(&before);
                    let frozen_after = retimed.track(source.id).unwrap().frozen.as_ref().unwrap();
                    assert_eq!(frozen_after.length_ticks, frozen_ticks);
                }
                TrackRenderMode::BounceInPlace => {
                    assert!(!track.filter.high_pass, "it is in the audio already");
                    assert_eq!(app.project.tracks.len(), track_count);
                    assert!(track.clips.is_empty());
                    assert_eq!(track.audio_clips.len(), 1);
                    assert_eq!(track.volume, source.volume);
                    assert_eq!(
                        app.selected_clip,
                        Some(SelectedClip::Audio(track.audio_clips[0].id))
                    );
                }
                TrackRenderMode::Bounce => {
                    assert!(track.muted);
                    assert_eq!(app.project.tracks[1].hardware_output, Some(1));
                    assert_eq!(app.project.tracks[1].output_bus, None);
                    assert_eq!(app.project.tracks[1].audio_clips.len(), 1);
                    assert_eq!(app.project.tracks[1].audio_clips[0].start_tick, 0);
                }
            }
            app.perform_undo(2.0);
            assert_eq!(app.project.track(source.id), Some(&source));
        }
    }
}
