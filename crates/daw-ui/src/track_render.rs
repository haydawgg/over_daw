//! Background rendering for bounce and freeze.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio, MAX_TRACKS, Project, TempoMap, TimeSignature, Track};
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
    Freeze,
}

pub(crate) struct TrackRenderJob {
    source: Track,
    tempo: TempoMap,
    signature: TimeSignature,
    mode: TrackRenderMode,
    result: mpsc::Receiver<Result<RenderedTrack, String>>,
}

struct RenderedTrack {
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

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
            egui::Button::new("Bounce to Audio"),
        )
        .clicked()
    {
        return Some(TrackRenderAction::Render(track.id, TrackRenderMode::Bounce));
    }
    ui.add_enabled(has_clips, egui::Button::new("Freeze Track"))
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
        if self
            .recording
            .session
            .as_ref()
            .is_some_and(|session| session.track_id == track_id)
        {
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

        self.snapshot_clap_states_into_project();
        let project = self.project.clone();
        let source = project.track(track_id).expect("checked track").clone();
        let origin = self.current_project_path.clone();
        let config = ExportConfig {
            sample_rate: self
                .audio_host
                .as_ref()
                .map_or(48_000, |host| host.sample_rate),
            format: WavFormat::Float32,
            ..ExportConfig::default()
        };
        let (send, result) = mpsc::channel();
        self.track_render = Some(TrackRenderJob {
            source,
            tempo: project.tempo_map(),
            signature: project.transport.time_signature,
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
        self.snapshot_clap_states_into_project();
        let track_id = job.source.id;
        if self.project.track(track_id) != Some(&job.source)
            || self.project.tempo_map() != job.tempo
            || self.project.transport.time_signature != job.signature
            || self
                .recording
                .session
                .as_ref()
                .is_some_and(|session| session.track_id == track_id)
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
        if self.gesture_in_progress {
            self.history.end_gesture(&self.project);
            self.gesture_in_progress = false;
        }
        let before = self.project.clone();
        let duration = render.audio.duration_secs();
        let mut length = job.tempo.seconds_to_tick(duration).max(1);
        if job.tempo.tick_to_seconds(length) < duration {
            length = length.saturating_add(1);
        }
        let reference = path.to_string_lossy().into_owned();
        let name = job.source.name;

        match job.mode {
            TrackRenderMode::Freeze => {
                let clip_id = self.project.allocate_id();
                let track = self.project.track_mut(track_id).expect("checked track");
                track.armed = false;
                track.frozen = Some(AudioClip {
                    id: clip_id,
                    name: format!("{name} Frozen"),
                    file_path: reference,
                    start_tick: 0,
                    length_ticks: length,
                    duration_secs: Some(duration),
                    // The render stands in for tick-based MIDI/plug-in content,
                    // so it must stay on the grid when the tempo changes later
                    // (stretched like any tempo-following clip) instead of
                    // keeping its seconds and drifting against the other tracks.
                    follow_tempo: true,
                    offset_secs: 0.0,
                    gain: 1.0,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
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
                // The stereo file already contains the source's pan. Compensate for
                // the center of the new track's equal-power panner.
                track.volume = std::f32::consts::SQRT_2;
                track.sends = job.source.sends;
                track.solo = job.source.solo;
                let clip = self
                    .project
                    .add_audio_clip(id, new_name, reference, 0, length)
                    .expect("new track accepts audio");
                if let Some(clip) = self.project.audio_clip_mut(id, clip) {
                    clip.duration_secs = Some(duration);
                }
                self.project.move_track(id, index + 1);
                let source = self.project.track_mut(track_id).expect("checked track");
                source.muted = true;
                source.solo = false;
                self.selected_track_id = Some(id);
                self.selected_clip = Some(SelectedClip::Audio(clip));
                self.timeline.selection = vec![(id, SelectedClip::Audio(clip))];
                self.set_status(format!("Bounced “{name}” to audio"), false, ui_time);
            }
        }
        self.audio_cache.insert(path, render.audio);
        self.history.record_snapshot(&before);
        self.sync_project_to_engine(false, Some(ui_time));
        self.update_dirty_state();
    }
}

fn render_track(
    project: Project,
    track_id: u64,
    origin: Option<PathBuf>,
    config: ExportConfig,
    mode: TrackRenderMode,
) -> Result<RenderedTrack, String> {
    let name = &project.track(track_id).expect("checked snapshot").name;
    let kind = match mode {
        TrackRenderMode::Bounce => "Bounce",
        TrackRenderMode::Freeze => "Freeze",
    };
    let file =
        reserve_render_path(origin.as_deref(), name, kind).map_err(|error| error.to_string())?;
    plugin_worker::render_track(project, file.to_path_buf(), origin, config, track_id)
        .map_err(|e| e.to_string())?;
    let audio = decode_audio_file(&file).map_err(|e| e.to_string())?;
    Ok(RenderedTrack { file, audio })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freeze_and_bounce_commit_rendered_media_and_are_undoable() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let source = daw_core::Track::clone(&app.project.tracks[0]);
        let config = ExportConfig {
            sample_rate: 8_000,
            format: WavFormat::Float32,
            ..Default::default()
        };

        for mode in [TrackRenderMode::Freeze, TrackRenderMode::Bounce] {
            let file = tempfile::NamedTempFile::new_in(dir.path())
                .unwrap()
                .into_temp_path();
            daw_engine::export_tracks_to_wav(
                &app.project,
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
            let (sender, result) = mpsc::channel();
            sender.send(Ok(RenderedTrack { file, audio })).ok().unwrap();
            app.track_render = Some(TrackRenderJob {
                source: source.clone(),
                tempo: app.project.tempo_map(),
                signature: app.project.transport.time_signature,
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
                TrackRenderMode::Bounce => {
                    assert!(track.muted);
                    assert_eq!(app.project.tracks[1].audio_clips.len(), 1);
                    assert_eq!(app.project.tracks[1].audio_clips[0].start_tick, 0);
                }
            }
            app.perform_undo(2.0);
            assert_eq!(app.project.track(source.id), Some(&source));
        }
    }
}
