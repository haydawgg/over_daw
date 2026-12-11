//! Offline audio clip processing: reverse, normalize, pitch shift, and
//! pitch-preserving time-stretch.
//!
//! Each edit renders the clip's source window to a new WAV beside the project's
//! recordings and points the clip at it, so undo simply restores the old file.

use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, DecodedAudio};
use daw_engine::{AudioEdit, MAX_CLIP_FRAMES, process_audio_window, write_recording_wav};
use tempfile::TempPath;

use crate::{DawApp, recording::reserve_render_path};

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

pub(crate) struct ClipProcessJob {
    process: ClipProcess,
    /// Project generation at request time; a result landing after a
    /// project switch is discarded instead of applied to the new project.
    project_generation: u64,
    result: mpsc::Receiver<Vec<Result<ClipOutput, String>>>,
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

impl DawApp {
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
        let mut inputs = Vec::new();
        for &(track_id, clip_id) in clips {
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
        let origin = self.current_project_path.clone();
        let (send, result) = mpsc::channel();
        std::thread::spawn(move || {
            let outputs = inputs
                .into_iter()
                .map(|input| process_clip(input, process, origin.as_deref()))
                .collect();
            let _ = send.send(outputs);
        });
        self.clip_process = Some(ClipProcessJob {
            process,
            project_generation: self.project_generation,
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
                vec![Err("the audio worker stopped".to_owned())]
            }
        };
        let job = self.clip_process.take().expect("checked job");
        let process = job.process;
        if job.project_generation != self.project_generation {
            self.set_status(
                "A clip changed during processing. Apply the edit again.",
                true,
                ui_time,
            );
            return;
        }
        if self.gesture_in_progress {
            self.history.end_gesture(&self.project);
            self.gesture_in_progress = false;
        }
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
            clip.file_path = path.to_string_lossy().into_owned();
            clip.offset_secs = 0.0;
            clip.source_window_secs = Some(duration);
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
        if applied > 0
            && !self.commit_edit(&before, crate::edit::Sync::AUDIO)
            && self.last_edit_rejected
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
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_ne!(clip.file_path, "take.wav", "points at the rendered file");
        assert_eq!(clip.offset_secs, 0.0);
        assert_eq!(clip.source_window_secs, Some(0.75), "stretched duration");
        assert_eq!(clip.length_ticks, 1_440, "960 ticks at 150%");
        assert!(!clip.follow_tempo, "baked stretch no longer follows tempo");
        assert!(clip.warp_markers.is_empty(), "warp pins cleared");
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
        }
        app.request_clip_process(ClipProcess::Stretch(150), &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        let clip = app.project.audio_clip(track, id).unwrap();
        assert_eq!(clip.length_ticks, 5_760, "3840 ticks at 150%");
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
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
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
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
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
        let mut app = crate::DawApp::new();
        let track = app.project.tracks[0].id;
        let id = app
            .project
            .add_audio_clip(track, "FrozenStale", "take.wav", 0, 960)
            .unwrap();
        app.audio_cache.insert("take.wav", source(2_000));
        let dir = crate::recording::recordings_dir(None);
        let wav_names = |dir: &std::path::Path| {
            let mut names = std::collections::HashSet::new();
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    // The recordings dir is shared with concurrently
                    // running tests; only this test's uniquely named render counts.
                    let ours = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("FrozenStale Reverse "));
                    if ours && path.extension().is_some_and(|ext| ext == "wav") {
                        names.insert(path);
                    }
                }
            }
            names
        };
        let before = wav_names(&dir);
        app.request_clip_process(ClipProcess::Reverse, &[(track, id)], 0.0);
        assert!(app.clip_process.is_some(), "job queued");
        // Wait for the worker's rendered file to appear.
        let mut rendered_path = None;
        for _ in 0..200 {
            if let Some(path) = wav_names(&dir).difference(&before).next() {
                rendered_path = Some(path.clone());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rendered_path = rendered_path.expect("worker wrote its render file");
        // Freeze while the result is in flight, then poll it in.
        let rendered_clip = app.project.audio_clip(track, id).unwrap().clone();
        app.project.track_mut(track).unwrap().frozen = Some(rendered_clip);
        for _ in 0..300 {
            app.poll_clip_process(0.1);
            if app.clip_process.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.clip_process.is_none(), "job completed");
        assert!(
            !rendered_path.exists(),
            "stale frozen completion must delete its render, not keep it: {rendered_path:?}"
        );
        let _ = std::fs::remove_file(&rendered_path);
    }
}
