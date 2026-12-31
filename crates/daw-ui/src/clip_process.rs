//! Offline audio clip processing: reverse, normalize, pitch shift, and
//! pitch-preserving time-stretch, and consolidation.
//!
//! Edits render new WAVs beside the project's recordings. Undo restores the
//! original clips and their media references.

use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio};
use daw_engine::{AudioEdit, MAX_CLIP_FRAMES, process_audio_window, write_recording_wav};
use tempfile::TempPath;

use crate::{DawApp, SelectedClip, recording::reserve_render_path};

/// An offline edit applied to the selected audio clips.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ClipProcess {
    Reverse,
    Normalize,
    Pitch(i8),
    /// Pitch-preserving time-stretch to this percentage of the original
    /// length (e.g. `150` renders 50% longer audio at the same pitch).
    Stretch(u16),
}

impl ClipProcess {
    fn edit(self) -> AudioEdit {
        match self {
            Self::Reverse => AudioEdit {
                reverse: true,
                ..AudioEdit::default()
            },
            Self::Normalize => AudioEdit {
                normalize: true,
                ..AudioEdit::default()
            },
            Self::Pitch(semitones) => AudioEdit {
                pitch_semitones: f32::from(semitones),
                ..AudioEdit::default()
            },
            // Zero pitch shift: `process_clip` asks the engine for a
            // different frame count, which time-stretches pitch-preservingly.
            Self::Stretch(_) => AudioEdit::default(),
        }
    }

    fn file_tag(self) -> String {
        match self {
            Self::Reverse => "Reverse".to_owned(),
            Self::Normalize => "Normalize".to_owned(),
            Self::Pitch(semitones) => format!("Pitch {semitones:+}"),
            Self::Stretch(percent) => format!("Stretch {percent}%"),
        }
    }

    pub(crate) fn verb(self) -> String {
        match self {
            Self::Reverse => "Reversed".to_owned(),
            Self::Normalize => "Normalized".to_owned(),
            Self::Pitch(semitones) => format!("Pitch shifted ({semitones:+} st)"),
            Self::Stretch(percent) => format!("Time-stretched ({percent}%)"),
        }
    }
}

/// One clip to process, snapshotted so a later edit can be detected.
struct ClipInput {
    track_id: u64,
    clip: AudioClip,
    source: Arc<DecodedAudio>,
    start_frame: usize,
    frames: usize,
    /// Frames to render for a Stretch: the scaled tick span's wall-clock
    /// duration at the current tempo. A baked stretch clears
    /// `follow_tempo`, so the rendered file must fill the scaled span —
    /// scaling the raw source window instead leaves silence (or a
    /// truncated tail) whenever the span's wall duration differs from the
    /// source window (e.g. after a tempo change on a followed clip).
    stretch_target_frames: usize,
}

struct ClipOutput {
    track_id: u64,
    clip: AudioClip,
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

enum ClipResult {
    Processed(ClipProcess, Vec<Result<ClipOutput, String>>),
    Consolidated(Result<Consolidation, String>),
}

struct StretchPlan {
    tempo: daw_core::TempoMap,
    groups: Vec<Vec<(u64, u64)>>,
}

impl StretchPlan {
    fn matches(&self, project: &daw_core::Project) -> bool {
        self.groups.iter().all(|group| {
            let (track, clip) = group[0];
            project.linked_audio_members(track, clip).as_ref() == Some(group)
        })
    }
}

pub(crate) struct ClipProcessJob {
    /// Project generation at request time; a result landing after a
    /// project switch is discarded instead of applied to the new project.
    project_generation: u64,
    stretch: Option<StretchPlan>,
    result: mpsc::Receiver<ClipResult>,
}

/// The source frames a clip plays: from its offset for its current duration.
fn source_window(clip: &AudioClip, tempo: &daw_core::TempoMap, rate: u32) -> (usize, usize) {
    let rate = f64::from(rate);
    let start = (clip.offset_secs.max(0.0) * rate).round() as usize;
    let frames = (clip.source_duration_secs(tempo) * rate).round().max(1.0) as usize;
    (start, frames)
}

/// Ticks after scaling `ticks` by `percent` (rounded, min 1, saturating).
fn scaled_ticks(ticks: u64, percent: u16) -> u64 {
    let scaled = (u128::from(ticks) * u128::from(percent) + 50) / 100;
    u64::try_from(scaled).unwrap_or(u64::MAX).max(1)
}

/// Frames a Stretch render must produce so the baked file fills the scaled
/// tick span (one loop cycle when looped) at the current tempo.
fn stretch_target_frames(
    clip: &AudioClip,
    tempo: &daw_core::TempoMap,
    rate: u32,
    percent: u16,
) -> usize {
    let span_ticks = if clip.looped {
        clip.loop_cycle_ticks()
    } else {
        clip.length_ticks
    };
    let scaled = scaled_ticks(span_ticks, percent);
    let start = clip.start_tick;
    let secs = (tempo.tick_to_seconds(start.saturating_add(scaled)) - tempo.tick_to_seconds(start))
        .max(0.0);
    let frames = (secs * f64::from(rate)).round() as usize;
    frames.clamp(1, MAX_CLIP_FRAMES)
}

fn process_clip(
    input: ClipInput,
    process: ClipProcess,
    origin: Option<&std::path::Path>,
) -> Result<ClipOutput, String> {
    let target_frames = match process {
        ClipProcess::Stretch(_) => input.stretch_target_frames.clamp(1, MAX_CLIP_FRAMES),
        _ => input.frames,
    };
    let audio = process_audio_window(
        &input.source,
        input.start_frame,
        input.frames,
        target_frames,
        process.edit(),
    )
    .map_err(|error| error.to_string())?;
    let file = reserve_render_path(origin, &input.clip.name, &process.file_tag())
        .map_err(|error| error.to_string())?;
    let interleaved: Vec<f32> = audio
        .left_slice()
        .iter()
        .zip(audio.right_slice())
        .flat_map(|(&l, &r)| [l, r])
        .collect();
    write_recording_wav(&file, audio.sample_rate, &interleaved)
        .map_err(|error| error.to_string())?;
    Ok(ClipOutput {
        track_id: input.track_id,
        clip: input.clip,
        file,
        audio,
    })
}

struct Consolidation {
    track_id: u64,
    clips: Vec<AudioClip>,
    tempo: daw_core::TempoMap,
    span: std::ops::Range<u64>,
    file: TempPath,
    audio: Arc<DecodedAudio>,
}

fn consolidate_audio(
    project: daw_core::Project,
    mut cache: daw_engine::AudioBufferCache,
    rate: u32,
    origin: Option<&std::path::Path>,
) -> Result<Consolidation, String> {
    // The worker snapshot contains only the requested clips on one track.
    let track = &project.tracks[0];
    let clips = &track.audio_clips;
    let start = clips.iter().map(|c| c.start_tick).min().unwrap();
    let end = clips.iter().map(AudioClip::end_tick).max().unwrap();
    let tempo = project.tempo_map();
    if tempo
        .tick_to_sample(end, rate)
        .saturating_sub(tempo.tick_to_sample(start, rate))
        > MAX_CLIP_FRAMES as u64
    {
        return Err("The selection is too long to consolidate".into());
    }
    let (schedule, warnings) = cache.build_schedule(&project);
    if let Some(error) = warnings.first() {
        return Err(format!("{}: {}", error.path, error.reason));
    }
    let expected: u64 = clips
        .iter()
        .map(|clip| {
            if clip.looped {
                clip.length_ticks.div_ceil(clip.loop_cycle_ticks().max(1))
            } else {
                1
            }
        })
        .sum();
    if schedule.clips.len() as u64 != expected {
        return Err("The full selection could not be scheduled".into());
    }
    let audio = Arc::new(daw_engine::graph::render_clip_window(
        schedule,
        track.id,
        &tempo,
        start..end,
        rate,
    )?);
    let file =
        reserve_render_path(origin, &clips[0].name, "Consolidated").map_err(|e| e.to_string())?;
    daw_engine::write_audio_buffer_wav(&file, &audio).map_err(|e| e.to_string())?;
    Ok(Consolidation {
        track_id: track.id,
        clips: clips.clone(),
        tempo,
        span: start..end,
        file,
        audio,
    })
}

impl DawApp {
    pub(super) fn consolidate_clip(&mut self, now: f64) {
        if self.clip_process.is_some() || self.recording.session.is_some() {
            self.set_status("Finish recording or processing audio first", true, now);
            return;
        }
        let (Some(track_id), Some(SelectedClip::Audio(primary))) =
            (self.selected_track_id, self.selected_clip)
        else {
            self.set_status("Select audio clips on one track", true, now);
            return;
        };
        let primary = (track_id, SelectedClip::Audio(primary));
        let selection = if self.timeline.selection.contains(&primary) {
            self.timeline.selection.as_slice()
        } else {
            std::slice::from_ref(&primary)
        };
        let mut project = self.project.clone();
        project
            .tracks
            .retain(|t| t.id == track_id && t.accepts_clips());
        let Some(track) = project.tracks.first_mut() else {
            self.set_status("Select an editable audio track", true, now);
            return;
        };
        let selected: std::collections::HashSet<_> = selection.iter().copied().collect();
        track
            .audio_clips
            .retain(|c| selected.contains(&(track_id, SelectedClip::Audio(c.id))));
        if track.audio_clips.len() != selected.len() || track.audio_clips.iter().any(|c| c.muted) {
            self.set_status("Select only unmuted audio clips on one track", true, now);
            return;
        }
        let mut cache = daw_engine::AudioBufferCache::default();
        // Pin the selected inputs so eviction cannot swap a snapshotted
        // buffer for a newly decoded version of the file mid-render.
        cache.retain_project_media(&project);
        let track = &project.tracks[0];
        for clip in &track.audio_clips {
            let path = std::path::Path::new(&clip.file_path);
            let Some(source) = self.audio_cache.get_cached(path) else {
                self.set_status(
                    format!("“{}” is missing or still loading", clip.name),
                    true,
                    now,
                );
                return;
            };
            cache.insert(path, Arc::clone(source));
        }
        let rate = self
            .audio
            .host
            .as_ref()
            .map_or(48_000, |host| host.sample_rate);
        let origin = self.doc.path.clone();
        let (send, result) = mpsc::channel();
        std::thread::spawn(move || {
            let output = consolidate_audio(project, cache, rate, origin.as_deref());
            let _ = send.send(ClipResult::Consolidated(output));
        });
        self.clip_process = Some(ClipProcessJob {
            project_generation: self.doc.generation,
            stretch: None,
            result,
        });
        self.set_status("Consolidating audio…", false, now);
    }

    fn apply_consolidation(&mut self, output: Consolidation, now: f64) {
        let Consolidation {
            track_id,
            clips,
            tempo,
            span,
            file,
            audio,
        } = output;
        let selected: std::collections::HashMap<_, _> =
            clips.iter().map(|clip| (clip.id, clip)).collect();
        if self.project.tempo_map() != tempo
            || self.recording.session.is_some()
            || !self.project.track(track_id).is_some_and(|track| {
                track.accepts_clips()
                    && track
                        .audio_clips
                        .iter()
                        .filter(|clip| selected.get(&clip.id) == Some(clip))
                        .count()
                        == selected.len()
            })
        {
            self.set_status("The clips or tempo changed. Consolidate again.", true, now);
            return;
        }
        let path = match file.keep() {
            Ok(path) => path,
            Err(error) => {
                self.set_status(
                    format!("Could not keep consolidated audio: {error}"),
                    true,
                    now,
                );
                return;
            }
        };
        let before = self.project.clone();
        self.project
            .track_mut(track_id)
            .unwrap()
            .audio_clips
            .retain(|c| !selected.contains_key(&c.id));
        let id = self
            .project
            .add_audio_clip(
                track_id,
                format!("{} Consolidated", clips[0].name),
                path.to_string_lossy(),
                span.start,
                span.end - span.start,
            )
            .expect("checked editable track");
        let clip = self.project.audio_clip_mut(track_id, id).unwrap();
        clip.color = clips[0].color;
        clip.source_window_secs = Some(audio.duration_secs());
        self.audio_cache.insert(path.clone(), audio);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Audio(id));
        self.timeline.selection = vec![(track_id, SelectedClip::Audio(id))];
        if self.commit_edit(&before, crate::edit::Sync::AUDIO) {
            self.set_status("Consolidated audio", false, now);
        } else if self.edits.last_edit_rejected() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Starts processing the given audio clips on a worker thread.
    pub(super) fn request_clip_process(
        &mut self,
        process: ClipProcess,
        clips: &[(u64, u64)],
        ui_time: f64,
    ) {
        if self.clip_process.is_some() {
            self.set_status("An audio edit is already running", true, ui_time);
            return;
        }
        let tempo = self.project.tempo_map();
        let mut targets = Vec::new();
        let mut stretch = None;
        if matches!(process, ClipProcess::Stretch(_)) {
            let mut groups = Vec::new();
            for &(track, clip) in clips {
                if targets.contains(&(track, clip)) {
                    continue;
                }
                let Some(group) = self.project.linked_audio_members(track, clip) else {
                    self.set_status(crate::timeline::LINK_WARNING, true, ui_time);
                    return;
                };
                targets.extend_from_slice(&group);
                groups.push(group);
            }
            stretch = Some(StretchPlan {
                tempo: tempo.clone(),
                groups,
            });
        } else {
            targets.extend_from_slice(clips);
        }
        let mut inputs = Vec::new();
        for (track_id, clip_id) in targets {
            let Some(clip) = self.project.audio_clip(track_id, clip_id) else {
                continue;
            };
            let Some(source) = self
                .audio_cache
                .get_cached(std::path::Path::new(&clip.file_path))
            else {
                self.set_status(
                    format!("“{}” is missing or still loading", clip.name),
                    true,
                    ui_time,
                );
                return;
            };
            let (start_frame, frames) = source_window(clip, &tempo, source.sample_rate);
            let stretch_percent = match process {
                ClipProcess::Stretch(percent) => percent,
                _ => 100,
            };
            inputs.push(ClipInput {
                track_id,
                clip: clip.clone(),
                source: Arc::clone(source),
                start_frame,
                frames,
                stretch_target_frames: stretch_target_frames(
                    clip,
                    &tempo,
                    source.sample_rate,
                    stretch_percent,
                ),
            });
        }
        if inputs.is_empty() {
            self.set_status("Select audio clips to process", true, ui_time);
            return;
        }
        let origin = self.doc.path.clone();
        let (send, result) = mpsc::channel();
        std::thread::spawn(move || {
            let outputs = inputs
                .into_iter()
                .map(|input| process_clip(input, process, origin.as_deref()))
                .collect();
            let _ = send.send(ClipResult::Processed(process, outputs));
        });
        self.clip_process = Some(ClipProcessJob {
            project_generation: self.doc.generation,
            stretch,
            result,
        });
        self.set_status("Processing audio…", false, ui_time);
    }

    /// Applies finished clip edits as one undo step.
    pub(super) fn poll_clip_process(&mut self, ui_time: f64) {
        let Some(job) = &self.clip_process else {
            return;
        };
        let outputs = match job.result.try_recv() {
            Ok(outputs) => outputs,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.clip_process = None;
                self.set_status("The audio worker stopped", true, ui_time);
                return;
            }
        };
        let job = self.clip_process.take().expect("checked job");
        if job.project_generation != self.doc.generation {
            self.set_status(
                "A clip changed during processing. Apply the edit again.",
                true,
                ui_time,
            );
            return;
        }
        if job
            .stretch
            .as_ref()
            .is_some_and(|plan| plan.tempo != self.project.tempo_map())
        {
            self.set_status(
                "Tempo changed during the stretch. Apply the edit again.",
                true,
                ui_time,
            );
            return;
        }
        if self.edits.dragging() {
            self.edits.end_drag(&self.project);
        }
        let (process, outputs) = match outputs {
            ClipResult::Processed(process, outputs) => (process, outputs),
            ClipResult::Consolidated(result) => {
                match result {
                    Ok(output) => self.apply_consolidation(output, ui_time),
                    Err(error) => {
                        self.set_status(format!("Consolidation failed: {error}"), true, ui_time)
                    }
                }
                return;
            }
        };
        if let Some(plan) = &job.stretch
            && !plan.matches(&self.project)
        {
            self.set_status(crate::timeline::LINK_WARNING, true, ui_time);
            return;
        }
        let tempo = self.project.tempo_map();
        let before = self.project.clone();
        let (mut applied, mut stale, mut errors) = (0, 0, Vec::new());
        let mut kept: Vec<std::path::PathBuf> = Vec::new();
        for output in outputs {
            let output = match output {
                Ok(output) => output,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            if self.project.audio_clip(output.track_id, output.clip.id) != Some(&output.clip) {
                stale += 1;
                continue;
            }
            // Applicability first: a track frozen (or clip removed) while
            // the worker rendered makes `audio_clip_mut` refuse. Dropping
            // `output` here deletes its temp file, so stale completions
            // never orphan a kept WAV in the Recordings folder.
            if self
                .project
                .audio_clip_mut(output.track_id, output.clip.id)
                .is_none()
            {
                stale += 1;
                continue;
            }
            let path = match output.file.keep() {
                Ok(path) => {
                    kept.push(path.clone());
                    path
                }
                Err(error) => {
                    errors.push(error.to_string());
                    continue;
                }
            };
            let duration = output.audio.duration_secs();
            // The track may have been frozen while the worker ran:
            // `audio_clip_mut` refuses frozen tracks, so drop the result
            // gracefully instead of panicking.
            let Some(clip) = self.project.audio_clip_mut(output.track_id, output.clip.id) else {
                stale += 1;
                continue;
            };
            let old_offset_secs = clip.offset_secs;
            // A followed clip's tick duration can differ from its source.
            // Gaps are measured in the original file's seconds.
            let scale = if matches!(process, ClipProcess::Stretch(_)) {
                let (_, frames) = source_window(clip, &tempo, output.audio.sample_rate);
                output.audio.frame_count() as f64 / frames as f64
            } else {
                1.
            };
            clip.file_path = path.to_string_lossy().into_owned();
            clip.offset_secs = 0.0;
            clip.source_window_secs = Some(duration);
            clip.recording_gaps.retain_mut(|gap| {
                let a = ((gap.0 - old_offset_secs) * scale).clamp(0., duration);
                let b = ((gap.1 - old_offset_secs) * scale).clamp(0., duration);
                *gap = if matches!(process, ClipProcess::Reverse) {
                    (duration - b, duration - a)
                } else {
                    (a, b)
                };
                b > a
            });
            clip.recording_gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
            if matches!(process, ClipProcess::Normalize) {
                // Markers pin absolute source positions in the OLD file;
                // rebase them into the normalized file (which starts at 0)
                // and prune any that fall outside it.
                for marker in &mut clip.warp_markers {
                    marker.source_secs -= old_offset_secs;
                }
                clip.warp_markers
                    .retain(|marker| marker.source_secs > 0.0 && marker.source_secs < duration);
            } else if matches!(
                process,
                ClipProcess::Reverse | ClipProcess::Pitch(_) | ClipProcess::Stretch(_)
            ) {
                // Warp pins describe the previous file's timing; never
                // apply them to the reversed/pitch-shifted/stretched audio.
                clip.warp_markers.clear();
            }
            if let ClipProcess::Stretch(percent) = process {
                // The baked audio is already the stretched length, so the
                // clip occupies proportionally more/less timeline. Assign
                // `follow_tempo` directly instead of `set_follow_tempo`:
                // that helper recomputes `duration_secs` from the old
                // window and retimes the clip, which would clobber the
                // stretched duration/length set here. A baked stretch must
                // not follow tempo again (its timing is already baked in).
                clip.length_ticks = scaled_ticks(clip.length_ticks, percent);
                if let Some(cycle) = clip.loop_length_ticks {
                    clip.loop_length_ticks = Some(scaled_ticks(cycle, percent));
                }
                clip.clamp_fades();
                clip.follow_tempo = false;
            }
            self.audio_cache.insert(path, output.audio);
            applied += 1;
        }
        // A failed or stale member must not leave the other mics stretched.
        // Check the new bounds too: another clip may now match the group.
        if let Some(plan) = &job.stretch
            && (stale > 0 || !errors.is_empty() || !plan.matches(&self.project))
        {
            self.project = before;
            for path in kept {
                self.audio_cache.invalidate_source(&path);
                let _ = std::fs::remove_file(path);
            }
            let reason = errors.first().map_or(
                "A clip changed or the linked clips no longer align",
                String::as_str,
            );
            self.set_status(format!("Stretch cancelled: {reason}"), true, ui_time);
            return;
        }
        if applied > 0
            && !self.commit_edit(&before, crate::edit::Sync::AUDIO)
            && self.edits.last_edit_rejected()
        {
            // Rejected (too large to save): the processed files are orphans.
            for path in &kept {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        let message = if let Some(error) = errors.first() {
            format!("Audio edit failed: {error}")
        } else if stale > 0 {
            "A clip changed during processing. Apply the edit again.".to_owned()
        } else {
            let noun = if applied == 1 { "clip" } else { "clips" };
            format!("{} {applied} audio {noun}", process.verb())
        };
        self.set_status(message, !errors.is_empty() || stale > 0, ui_time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests check the result of real background work, not its speed.
    // Wait on the worker's actual message, then hand it to the same
    // nonblocking poll that the UI uses. The timeout is only a hang guard.
    fn completed_clip_result(app: &DawApp) -> ClipResult {
        app.clip_process
            .as_ref()
            .expect("clip job queued")
            .result
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("clip worker must send a result")
    }

    fn deliver_clip_result(app: &mut DawApp, result: ClipResult) {
        let (tx, rx) = mpsc::channel();
        tx.send(result).unwrap();
        app.clip_process.as_mut().expect("clip job queued").result = rx;
        app.poll_clip_process(0.1);
        assert!(app.clip_process.is_none(), "completed clip job consumed");
    }

    fn finish_clip_job(app: &mut DawApp) {
        let result = completed_clip_result(app);
        deliver_clip_result(app, result);
    }

    #[test]
    fn consolidation_bakes_selected_cycles_fades_and_tempo_gap_and_undo_restores_sources() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("test.overdaw"));
        app.project = crate::empty_project();
        app.project.transport.bpm = 120.0;
        app.project.tempo_points = vec![daw_core::TempoPoint {
            tick: 1920,
            bpm: 60.0,
        }];
        let track = app.project.tracks[0].id;
        let first = app
            .project
            .add_audio_clip(track, "One", "take.wav", 960, 960)
            .unwrap();
        let second = app
            .project
            .add_audio_clip(track, "Two", "take.wav", 2400, 960)
            .unwrap();
        let untouched = app
            .project
            .add_audio_clip(track, "Other", "take.wav", 1920, 480)
            .unwrap();
        let clip = app.project.audio_clip_mut(track, first).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(480);
        clip.offset_secs = 0.25;
        clip.gain = 0.5;
        clip.fade_in_ticks = 480;
        clip.fade_in_curve = daw_core::FadeCurve::Linear;
        app.audio_cache.insert("take.wav", source(1000));
        app.selected_track_id = Some(track);
        app.selected_clip = Some(SelectedClip::Audio(first));
        app.timeline.selection = vec![
            (track, SelectedClip::Audio(first)),
            (track, SelectedClip::Audio(second)),
        ];
        let before = app.project.tracks[0].audio_clips.clone();
        app.consolidate_clip(0.0);
        finish_clip_job(&mut app);
        let Some(SelectedClip::Audio(id)) = app.selected_clip else {
            panic!("missing output")
        };
        let result = app.project.audio_clip(track, id).unwrap();
        assert_eq!((result.start_tick, result.length_ticks), (960, 2400));
        assert_eq!(result.gain, 1.0);
        assert!(!result.looped);
        assert_eq!(result.fade_in_ticks, 0);
        assert!(app.project.audio_clip(track, untouched).is_some());
        let audio = daw_engine::decode_audio_file(result.file_path.as_ref()).unwrap();
        let samples = audio.left_slice();
        let rate = audio.sample_rate as usize;
        assert_eq!(samples.len(), rate * 2);
        assert!((samples[rate / 8] - 0.046875).abs() < 1e-4);
        assert!((samples[rate * 3 / 8] - 0.09375).abs() < 1e-4);
        assert_eq!(samples[rate * 3 / 4], 0.0);
        assert!((samples[rate * 3 / 2] - 0.25).abs() < 1e-4);
        app.perform_undo(1.0);
        assert_eq!(app.project.tracks[0].audio_clips, before);
        app.perform_redo(2.0);
        assert!(app.project.audio_clip(track, id).is_some());
    }

    #[test]
    fn consolidation_discards_stale_tempo_even_if_clip_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("test.overdaw"));
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "One", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(1000));
        app.selected_track_id = Some(track);
        app.selected_clip = Some(SelectedClip::Audio(id));
        app.consolidate_clip(0.0);
        assert!(app.clip_process.is_some());
        app.project.transport.bpm += 10.0;
        finish_clip_job(&mut app);
        // A failed render would also leave the source untouched; require
        // the stale-tempo rejection, not merely an unchanged file path.
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|s| s.contains("clips or tempo changed"))
        );
        assert_eq!(
            app.project.audio_clip(track, id).unwrap().file_path,
            "take.wav"
        );
    }

    fn source(frames: usize) -> Arc<DecodedAudio> {
        let left: Vec<f32> = (0..frames)
            .map(|i| i as f32 / frames as f32 * 0.5)
            .collect();
        let right = left.iter().map(|s| -s).collect();
        Arc::new(DecodedAudio::from_channels(1_000, left, right, Vec::new()))
    }

    fn clip(offset_secs: f64, duration_secs: f64) -> AudioClip {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let id = project
            .add_audio_clip(track, "Take", "take.wav".to_owned(), 0, 960)
            .unwrap();
        let mut clip = project.audio_clip(track, id).unwrap().clone();
        clip.offset_secs = offset_secs;
        clip.source_window_secs = Some(duration_secs);
        clip
    }

    #[test]
    fn reverse_and_normalize_render_the_clip_window_to_a_wav() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("Song.json");
        let source = source(2_000);
        let clip = clip(0.5, 1.0);
        let (start_frame, frames) =
            source_window(&clip, &daw_core::TempoMap::constant(120.0), 1_000);
        assert_eq!((start_frame, frames), (500, 1_000));

        let input = |clip: &AudioClip| ClipInput {
            track_id: 1,
            clip: clip.clone(),
            source: Arc::clone(&source),
            start_frame,
            frames,
            stretch_target_frames: frames,
        };
        let reversed =
            process_clip(input(&clip), ClipProcess::Reverse, Some(&project_path)).unwrap();
        assert_eq!(reversed.audio.left_slice().len(), 1_000);
        assert_eq!(reversed.audio.left_slice()[0], source.left_slice()[1_499]);
        assert_eq!(reversed.audio.right_slice()[999], source.right_slice()[500]);
        let decoded = daw_engine::decode_audio_file(&reversed.file).unwrap();
        assert_eq!(decoded.left_slice().len(), 1_000);
        assert_eq!(decoded.left_slice()[0], source.left_slice()[1_499]);

        let normalized =
            process_clip(input(&clip), ClipProcess::Normalize, Some(&project_path)).unwrap();
        let peak = normalized
            .audio
            .left_slice()
            .iter()
            .chain(normalized.audio.right_slice())
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!((peak - 1.0).abs() < 1e-6, "peak {peak}");
    }
    #[test]
    fn stretch_scaling_rounds_clamps_and_keeps_minimum() {
        assert_eq!(scaled_ticks(960, 150), 1_440);
        assert_eq!(scaled_ticks(960, 50), 480);
        assert_eq!(scaled_ticks(960, 75), 720);
        assert_eq!(scaled_ticks(3, 50), 2, "1.5 rounds up");
        assert_eq!(scaled_ticks(1, 50), 1, "0.5 rounds up to the minimum");
        assert_eq!(scaled_ticks(0, 200), 1);
        assert_eq!(scaled_ticks(u64::MAX, 200), u64::MAX, "saturates");
    }

    #[test]
    fn stretch_renders_scaled_frame_count_to_a_wav() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("Song.json");
        let source = source(2_000);
        let clip = clip(0.5, 1.0);
        let (start_frame, frames) =
            source_window(&clip, &daw_core::TempoMap::constant(120.0), 1_000);
        assert_eq!((start_frame, frames), (500, 1_000));
        let input = |stretch_target_frames: usize| ClipInput {
            track_id: 1,
            clip: clip.clone(),
            source: Arc::clone(&source),
            start_frame,
            frames,
            stretch_target_frames,
        };

        let stretched =
            process_clip(input(1_500), ClipProcess::Stretch(150), Some(&project_path)).unwrap();
        assert_eq!(stretched.audio.left_slice().len(), 1_500);
        assert_eq!(stretched.audio.sample_rate, 1_000);
        assert_eq!(stretched.audio.duration_secs(), 1.5);
        let decoded = daw_engine::decode_audio_file(&stretched.file).unwrap();
        assert_eq!(
            decoded.left_slice().len(),
            1_500,
            "WAV holds the stretched length"
        );

        let shrunk =
            process_clip(input(500), ClipProcess::Stretch(50), Some(&project_path)).unwrap();
        assert_eq!(shrunk.audio.left_slice().len(), 500);
        assert_eq!(shrunk.audio.duration_secs(), 0.5);
        let decoded = daw_engine::decode_audio_file(&shrunk.file).unwrap();
        assert_eq!(decoded.left_slice().len(), 500);
    }

    #[test]
    fn poll_stretch_scales_clip_length_and_clears_tempo_state() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        {
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            // 960 ticks at the default 120 BPM is a 0.5 s tick span.
            clip.source_window_secs = Some(0.5);
            clip.follow_tempo = true;
            clip.warp_markers = vec![daw_core::WarpMarker {
                source_secs: 0.25,
                offset_ticks: 480,
            }];
        }
        app.request_clip_process(ClipProcess::Stretch(150), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        finish_clip_job(&mut app);
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_ne!(clip.file_path, "take.wav", "points at the rendered file");
        assert_eq!(clip.offset_secs, 0.0);
        assert_eq!(clip.source_window_secs, Some(0.75), "stretched duration");
        assert_eq!(clip.length_ticks, 1_440, "960 ticks at 150%");
        assert!(!clip.follow_tempo, "baked stretch no longer follows tempo");
        assert!(clip.warp_markers.is_empty(), "warp pins cleared");
    }

    #[test]
    fn stretch_rejects_completed_render_after_tempo_changes() {
        let mut app = crate::DawApp::new();
        app.project.transport.bpm = 120.0;
        let dir = tempfile::tempdir().unwrap();
        app.doc.path = Some(dir.path().join("song.overdaw.json"));
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        let original = app.project.audio_clip(track, id).unwrap().clone();
        let undo = app.edits.undo_len();
        app.request_clip_process(ClipProcess::Stretch(200), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some());
        app.project.transport.bpm = 60.0;
        finish_clip_job(&mut app);
        assert_eq!(app.project.audio_clip(track, id), Some(&original));
        assert_eq!(app.edits.undo_len(), undo);
        assert!(
            app.status_messages_for_test()
                .iter()
                .any(|s| s.contains("Tempo changed during the stretch"))
        );
        let recordings = crate::recording::recordings_dir(app.doc.path.as_deref());
        assert_eq!(
            std::fs::read_dir(recordings).unwrap().count(),
            0,
            "discard the stale rendered file"
        );
    }

    #[test]
    fn poll_stretch_on_follow_tempo_clip_fills_scaled_timeline() {
        let mut app = crate::DawApp::new();
        app.project.transport.bpm = 60.0;
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 3_840)
            .unwrap();
        app.audio_cache.insert("take.wav", source(4_000));
        {
            // At 60 BPM the 3840-tick span lasts 4 s of timeline, but the
            // followed source window is only 2 s.
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            clip.source_window_secs = Some(2.0);
            clip.follow_tempo = true;
            clip.recording_gaps = vec![(1., 1.2)];
        }
        app.request_clip_process(ClipProcess::Stretch(150), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        finish_clip_job(&mut app);
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_eq!(clip.length_ticks, 5_760, "3840 ticks at 150%");
        let (start, end) = clip.recording_gaps[0];
        assert!((start - 3.).abs() < 1e-6 && (end - 3.6).abs() < 1e-6);
        assert_eq!(
            clip.source_window_secs,
            Some(6.0),
            "rendered audio fills the scaled 5760 ticks at 60 BPM (6 s)"
        );
    }

    #[test]
    fn poll_clip_process_after_freeze_does_not_panic() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        app.request_clip_process(ClipProcess::Reverse, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        // Freeze the track while the worker runs: the finished result
        // must be dropped as stale, never applied (or panicked on).
        let rendered = app.project.audio_clip(track, id).unwrap().clone();
        app.project.track_mut(track).unwrap().frozen = Some(rendered);
        finish_clip_job(&mut app);
        let clip = app
            .project
            .track(track)
            .unwrap()
            .audio_clips
            .iter()
            .find(|c| c.id == id)
            .unwrap();
        assert_eq!(clip.file_path, "take.wav", "frozen clip untouched");
    }

    #[test]
    fn normalize_rebases_warp_markers_into_new_file_coords() {
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Take", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        {
            let clip = app.project.audio_clip_mut(track, id).unwrap();
            clip.offset_secs = 0.5;
            clip.source_window_secs = Some(1.0);
            clip.warp_markers = vec![
                daw_core::WarpMarker {
                    source_secs: 0.4, // before the window: pruned
                    offset_ticks: 240,
                },
                daw_core::WarpMarker {
                    source_secs: 1.0, // inside: rebased to 0.5
                    offset_ticks: 480,
                },
                daw_core::WarpMarker {
                    source_secs: 1.75, // after the window: pruned
                    offset_ticks: 720,
                },
            ];
        }
        app.request_clip_process(ClipProcess::Normalize, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        finish_clip_job(&mut app);
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_eq!(clip.offset_secs, 0.0);
        assert_eq!(clip.source_window_secs, Some(1.0));
        assert_eq!(
            clip.warp_markers.len(),
            1,
            "out-of-window markers pruned, got {:?}",
            clip.warp_markers
        );
        assert!(
            (clip.warp_markers[0].source_secs - 0.5).abs() < 1e-9,
            "marker rebased by -old_offset (1.0 -> 0.5), got {}",
            clip.warp_markers[0].source_secs
        );
        assert_eq!(clip.warp_markers[0].offset_ticks, 480);
    }

    #[test]
    fn frozen_stale_completion_deletes_rendered_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::DawApp::new();
        app.doc.path = Some(dir.path().join("Song.overdaw"));
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "Frozen stale", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        app.request_clip_process(ClipProcess::Reverse, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");

        // Hold the real completed result before the UI can consume it: no
        // directory polling, partial WAV observation or other test's render.
        let result = completed_clip_result(&app);
        let ClipResult::Processed(ClipProcess::Reverse, outputs) = &result else {
            panic!("expected reverse result");
        };
        let [Ok(output)] = outputs.as_slice() else {
            panic!("expected one successfully rendered clip");
        };
        let rendered_path = output.file.to_path_buf();
        assert!(rendered_path.is_file(), "worker wrote its render file");

        let rendered_clip = app.project.audio_clip(track, id).unwrap().clone();
        app.project.track_mut(track).unwrap().frozen = Some(rendered_clip);
        deliver_clip_result(&mut app, result);
        assert!(
            !rendered_path.exists(),
            "stale frozen completion must delete its render, not keep it: {rendered_path:?}"
        );
    }

    #[test]
    fn stretch_keeps_linked_mics_aligned_or_discards_both_renders() {
        for stale in [false, true] {
            let mut app = DawApp::new();
            let dir = tempfile::tempdir().unwrap();
            app.doc.path = Some(dir.path().join("linked.overdaw.json"));
            let lead = app.project.tracks[0].id;
            let room = app.project.add_track("Room").unwrap();
            let mut members = Vec::new();
            for (track, file) in [(lead, "lead.wav"), (room, "room.wav")] {
                app.project.track_mut(track).unwrap().edit_group = 1;
                let clip = app
                    .project
                    .add_audio_clip(track, file, file, 0, 960)
                    .unwrap();
                app.audio_cache.insert(file, source(2_000));
                members.push((track, clip));
            }
            app.request_clip_process(ClipProcess::Stretch(150), &members[..1], 0.);
            if stale {
                app.project.audio_clip_mut(room, members[1].1).unwrap().gain = 0.25;
            }
            let before = app.project.clone();
            finish_clip_job(&mut app);
            if stale {
                assert_eq!(app.project, before);
                let folder = crate::recording::recordings_dir(app.doc.path.as_deref());
                assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
            } else {
                for (track, id) in members {
                    assert_eq!(
                        app.project.audio_clip(track, id).unwrap().length_ticks,
                        1440
                    );
                }
                assert_eq!(app.edits.undo_len(), 1);
            }
        }
    }
}
