//! Strip Silence: keep the audible parts of an audio clip and remove the
//! quiet gaps between them, previewed on the arrangement before one Undo step.
//!
//! The clip is rendered off the UI thread exactly as it plays (gain, fades,
//! warp, resampling), so the threshold judges what the listener hears. The
//! settings then only re-walk that analysis, which keeps slider drags live.
//! Nothing touches the audio thread until Apply, which commits through the
//! ordinary audio-clip schedule swap.

use std::ops::Range;
use std::sync::{Arc, mpsc};

use daw_core::{AudioClip, TempoMap};
use daw_engine::{MAX_CLIP_FRAMES, SilenceMap, SilenceSettings};
use eframe::egui;

use crate::{DawApp, SelectedClip, edit, theme};

/// An open Strip Silence panel for one audio clip.
pub(crate) struct StripSilence {
    pub(crate) track_id: u64,
    pub(crate) clip_id: u64,
    pub(crate) settings: SilenceSettings,
    /// The clip and tempo map as analysed. A change to either restarts it.
    clip: AudioClip,
    tempo: TempoMap,
    rate: u32,
    analysis: Analysis,
}

enum Analysis {
    Running(mpsc::Receiver<Result<SilenceMap, String>>),
    Ready(Arc<SilenceMap>),
    Failed(String),
}

/// What Apply would do to the clip.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StripPlan {
    /// Song-tick ranges to keep, sorted and separated by removed gaps.
    pub keep: Vec<Range<u64>>,
    /// Removed gaps, for the arrangement preview.
    pub removed: Vec<Range<u64>>,
    pub removed_secs: f64,
    pub clip_secs: f64,
}

/// Why the current settings cannot strip anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoPlan {
    AllQuiet,
    NothingQuiet,
}

impl NoPlan {
    fn message(self) -> &'static str {
        match self {
            Self::AllQuiet => "The whole clip is below the threshold. Lower it to keep some audio.",
            Self::NothingQuiet => {
                "No gap stays quiet that long. Raise the threshold or shorten the minimum gap."
            }
        }
    }
}

/// The first tick at or after `sample`, so a kept range never starts late
/// or ends early on the sample grid.
fn tick_at_or_after(tempo: &TempoMap, sample: u64, rate: u32) -> u64 {
    let tick = tempo.sample_to_tick_floor(sample, rate);
    if tempo.tick_to_sample(tick, rate) >= sample {
        tick
    } else {
        tick + 1
    }
}

/// The last tick at or before `sample`.
fn tick_at_or_before(tempo: &TempoMap, sample: u64, rate: u32) -> u64 {
    let mut tick = tempo.sample_to_tick_floor(sample, rate);
    while tick > 0 && tempo.tick_to_sample(tick, rate) > sample {
        tick -= 1;
    }
    tick
}

/// Maps analysed frame regions (relative to the clip's first sample) to
/// song ticks inside the clip, merging ranges that touch after rounding.
pub(crate) fn plan(
    map: &SilenceMap,
    settings: SilenceSettings,
    clip: &AudioClip,
    tempo: &TempoMap,
) -> Result<StripPlan, NoPlan> {
    let rate = map.sample_rate();
    let (start, end) = (clip.start_tick, clip.end_tick());
    let first_sample = tempo.tick_to_sample(start, rate);
    let mut keep: Vec<Range<u64>> = Vec::new();
    for region in map.regions(settings) {
        let from = tick_at_or_before(tempo, first_sample + region.start as u64, rate).max(start);
        let to = tick_at_or_after(tempo, first_sample + region.end as u64, rate).min(end);
        if from >= to {
            continue;
        }
        match keep.last_mut() {
            Some(last) if from <= last.end => last.end = last.end.max(to),
            _ => keep.push(from..to),
        }
    }
    if keep.is_empty() {
        return Err(NoPlan::AllQuiet);
    }
    if keep.len() == 1 && keep[0] == (start..end) {
        return Err(NoPlan::NothingQuiet);
    }
    let mut removed = Vec::new();
    let mut cursor = start;
    for range in &keep {
        if range.start > cursor {
            removed.push(cursor..range.start);
        }
        cursor = range.end;
    }
    if cursor < end {
        removed.push(cursor..end);
    }
    let secs =
        |range: &Range<u64>| tempo.tick_to_seconds(range.end) - tempo.tick_to_seconds(range.start);
    Ok(StripPlan {
        removed_secs: removed.iter().map(secs).sum(),
        clip_secs: secs(&(start..end)),
        keep,
        removed,
    })
}

/// Renders one clip as it plays, on a worker, and analyses the result.
fn analyse(
    mut project: daw_core::Project,
    track_id: u64,
    clip: AudioClip,
    source: Arc<daw_core::DecodedAudio>,
    rate: u32,
) -> Result<SilenceMap, String> {
    project.tracks.retain(|t| t.id == track_id);
    let track = project.tracks.first_mut().ok_or("The track was removed")?;
    track.audio_clips = vec![clip.clone()];
    let tempo = project.tempo_map();
    let frames = tempo
        .tick_to_sample(clip.end_tick(), rate)
        .saturating_sub(tempo.tick_to_sample(clip.start_tick, rate));
    if frames > MAX_CLIP_FRAMES as u64 {
        return Err("This clip is too long to analyse".into());
    }
    let mut cache = daw_engine::AudioBufferCache::default();
    cache.retain_project_media(&project);
    cache.insert(std::path::Path::new(&clip.file_path), source);
    let (schedule, warnings) = cache.build_schedule(&project);
    if let Some(warning) = warnings.first() {
        return Err(warning.reason.clone());
    }
    let audio = daw_engine::graph::render_clip_window(
        schedule,
        track_id,
        &tempo,
        clip.start_tick..clip.end_tick(),
        rate,
    )?;
    Ok(SilenceMap::new(
        rate,
        audio.left_slice().to_vec(),
        audio.right_slice().to_vec(),
    ))
}

impl StripSilence {
    pub(crate) fn plan(&self) -> Option<Result<StripPlan, NoPlan>> {
        match &self.analysis {
            Analysis::Ready(map) => Some(plan(map, self.settings, &self.clip, &self.tempo)),
            _ => None,
        }
    }
}

impl DawApp {
    /// Whether an analysis worker is still running, so the UI polls it.
    pub(crate) fn strip_silence_measuring(&self) -> bool {
        self.strip_silence
            .as_ref()
            .is_some_and(|open| matches!(open.analysis, Analysis::Running(_)))
    }

    fn strip_silence_refusal(&self, track_id: u64, clip_id: u64) -> Option<&'static str> {
        let track = self.project.track(track_id)?;
        let clip = self.project.audio_clip(track_id, clip_id)?;
        if self.recording.session.is_some() || self.recording.is_finalizing() {
            Some("Finish recording first")
        } else if track.is_frozen() {
            Some("Unfreeze the track to edit its clips")
        } else if track.edit_group != 0 {
            Some("Take the track out of its Edit group to strip one microphone")
        } else if clip.muted {
            Some("Unmute the clip so its level can be measured")
        } else {
            None
        }
    }

    /// Opens Strip Silence for the selected audio clip in the clip editor.
    pub(crate) fn open_strip_silence(&mut self, now: f64) {
        let (Some(track_id), Some(SelectedClip::Audio(clip_id))) =
            (self.selected_track_id, self.selected_clip)
        else {
            self.set_status("Select an audio clip first", true, now);
            return;
        };
        if let Some(reason) = self.strip_silence_refusal(track_id, clip_id) {
            self.set_status(reason, true, now);
            return;
        }
        let settings = self
            .strip_silence
            .as_ref()
            .map_or_else(SilenceSettings::default, |open| open.settings);
        self.timeline.selection = vec![(track_id, SelectedClip::Audio(clip_id))];
        self.bottom_tab = crate::BottomTab::PianoRoll;
        self.start_strip_silence(track_id, clip_id, settings);
    }

    fn start_strip_silence(&mut self, track_id: u64, clip_id: u64, settings: SilenceSettings) {
        let Some(clip) = self.project.audio_clip(track_id, clip_id).cloned() else {
            self.strip_silence = None;
            return;
        };
        let tempo = self.project.tempo_map();
        let rate = self
            .audio
            .host
            .as_ref()
            .map_or(48_000, |host| host.sample_rate);
        let source = self
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .cloned();
        let analysis = if let Some(source) = source {
            let (send, receive) = mpsc::channel();
            let project = self.project.clone();
            let job_clip = clip.clone();
            std::thread::spawn(move || {
                let _ = send.send(analyse(project, track_id, job_clip, source, rate));
            });
            Analysis::Running(receive)
        } else {
            Analysis::Failed("The clip's audio is missing or still loading".into())
        };
        self.strip_silence = Some(StripSilence {
            track_id,
            clip_id,
            settings,
            clip,
            tempo,
            rate,
            analysis,
        });
    }

    /// Per frame: finish a running analysis, follow edits to the clip, close
    /// when it goes away, and publish the arrangement preview.
    pub(crate) fn update_strip_silence(&mut self) {
        self.timeline.strip_preview = None;
        let Some(open) = &mut self.strip_silence else {
            return;
        };
        let (track_id, clip_id) = (open.track_id, open.clip_id);
        let still_selected = self.selected_track_id == Some(track_id)
            && self.selected_clip == Some(SelectedClip::Audio(clip_id));
        if !still_selected || self.strip_silence_refusal(track_id, clip_id).is_some() {
            self.strip_silence = None;
            return;
        }
        let open = self.strip_silence.as_mut().expect("checked above");
        if let Analysis::Running(receive) = &open.analysis {
            match receive.try_recv() {
                Ok(Ok(map)) => open.analysis = Analysis::Ready(Arc::new(map)),
                Ok(Err(error)) => open.analysis = Analysis::Failed(error),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    open.analysis = Analysis::Failed("The analysis stopped unexpectedly".into());
                }
            }
        }
        // Wait out a drag, then measure the clip again as it now plays.
        let current = self.project.audio_clip(track_id, clip_id);
        let rate = self
            .audio
            .host
            .as_ref()
            .map_or(48_000, |host| host.sample_rate);
        if !self.edits.dragging()
            && (current != Some(&open.clip)
                || self.project.tempo_map() != open.tempo
                || rate != open.rate)
        {
            let settings = open.settings;
            self.start_strip_silence(track_id, clip_id, settings);
            return;
        }
        if current != Some(&open.clip) {
            return;
        }
        if let Some(Ok(plan)) = open.plan() {
            self.timeline.strip_preview = Some(crate::timeline::StripPreview {
                track_id,
                clip_id,
                removed: plan.removed,
            });
        }
    }

    fn apply_strip_silence(&mut self, now: f64) {
        let Some(open) = &self.strip_silence else {
            return;
        };
        let (track_id, clip_id) = (open.track_id, open.clip_id);
        let Some(Ok(plan)) = open.plan() else {
            return;
        };
        let pieces = self.edit(edit::Sync::AUDIO, |app| {
            app.project.keep_audio_ranges(track_id, clip_id, &plan.keep)
        });
        let Some(pieces) = pieces else {
            self.set_status(
                "The clip changed. Check the preview and try again.",
                true,
                now,
            );
            return;
        };
        self.strip_silence = None;
        self.selected_clip = pieces.first().map(|&id| SelectedClip::Audio(id));
        self.timeline.selection = pieces
            .iter()
            .map(|&id| (track_id, SelectedClip::Audio(id)))
            .collect();
        let gaps = plan.removed.len();
        self.set_undoable_status(
            format!(
                "Removed {gaps} silent gap{} ({:.1} s) and kept {} part{}",
                if gaps == 1 { "" } else { "s" },
                plan.removed_secs,
                pieces.len(),
                if pieces.len() == 1 { "" } else { "s" },
            ),
            now,
        );
    }

    /// The Strip Silence row above the audio clip editor.
    pub(crate) fn draw_strip_silence(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        let Some(open) = &mut self.strip_silence else {
            return;
        };
        let defaults = SilenceSettings::default();
        let mut apply = false;
        let mut close = false;
        let peak = match &open.analysis {
            Analysis::Ready(map) => Some(map.peak_db()),
            _ => None,
        };
        let plan = open.plan();
        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::heading("Strip Silence").size(15.0));
                ui.add_space(6.0);
                let settings = &mut open.settings;
                ui.label("Threshold");
                ui.add(
                    theme::Slider::new(
                        &mut settings.threshold_db,
                        SilenceSettings::THRESHOLD_MIN_DB..=SilenceSettings::THRESHOLD_MAX_DB,
                    )
                    .reset(defaults.threshold_db)
                    .width(112.0)
                    .label("Threshold"),
                )
                .on_hover_text("Audio quieter than this counts as silence. Double-click to reset.");
                ui.label(
                    egui::RichText::new(format!("{:.0} dB", settings.threshold_db))
                        .font(theme::typography::label_mono()),
                );
                ui.separator();
                ui.label("Gaps over");
                let (lo, hi) = SilenceSettings::MIN_SILENCE_RANGE_MS;
                ui.add(
                    theme::Slider::new(&mut settings.min_silence_ms, lo..=hi)
                        .logarithmic(true)
                        .reset(defaults.min_silence_ms)
                        .width(96.0)
                        .label("Minimum gap"),
                )
                .on_hover_text("Only quiet stretches at least this long are removed");
                ui.label(
                    egui::RichText::new(format!("{:.0} ms", settings.min_silence_ms))
                        .font(theme::typography::label_mono()),
                );
                ui.separator();
                let (lo, hi) = SilenceSettings::KEEP_RANGE_MS;
                for (label, value, tip) in [
                    (
                        "Keep before",
                        &mut settings.keep_before_ms,
                        "Audio kept ahead of each sound, for breaths and soft attacks",
                    ),
                    (
                        "after",
                        &mut settings.keep_after_ms,
                        "Audio kept after each sound, for decays and room tails",
                    ),
                ] {
                    ui.label(label);
                    ui.add(crate::theme::boxed(
                        egui::DragValue::new(value)
                            .range(lo..=hi)
                            .speed(1.0)
                            .suffix(" ms"),
                    ))
                    .on_hover_text(tip);
                }
            });
            ui.horizontal(|ui| {
                let (text, color) = match (&open.analysis, &plan) {
                    (Analysis::Running(_), _) => {
                        ui.spinner();
                        (
                            "Measuring the clip…".to_owned(),
                            theme::palette::text_muted(),
                        )
                    }
                    (Analysis::Failed(error), _) => {
                        (error.clone(), theme::role::ON_DANGER_CONTAINER)
                    }
                    (_, Some(Ok(plan))) => (
                        format!(
                            "Keeps {} part{} · removes {:.1} s of {:.1} s",
                            plan.keep.len(),
                            if plan.keep.len() == 1 { "" } else { "s" },
                            plan.removed_secs,
                            plan.clip_secs,
                        ),
                        theme::role::display(),
                    ),
                    (_, Some(Err(reason))) => (
                        reason.message().to_owned(),
                        theme::role::ON_DANGER_CONTAINER,
                    ),
                    (_, None) => (String::new(), theme::palette::text_muted()),
                };
                ui.add(egui::Label::new(egui::RichText::new(text).color(color)).truncate());
                if let Some(peak) = peak.filter(|p| p.is_finite()) {
                    ui.label(
                        egui::RichText::new(format!("Clip peak {peak:.1} dBFS"))
                            .color(theme::palette::text_muted()),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = matches!(plan, Some(Ok(_)));
                    let gaps = match &plan {
                        Some(Ok(plan)) => plan.removed.len(),
                        _ => 0,
                    };
                    let label = if gaps == 1 {
                        "Remove 1 Gap".to_owned()
                    } else if gaps > 1 {
                        format!("Remove {gaps} Gaps")
                    } else {
                        "Remove Gaps".to_owned()
                    };
                    if ui
                        .add_enabled(ready, theme::Button::primary(label))
                        .on_hover_text(
                            "Split the clip and delete the quiet parts. One Undo restores it.",
                        )
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.add(theme::Button::new("Close")).clicked() {
                        close = true;
                    }
                });
            });
        });
        open.settings = open.settings.sanitized();
        if apply {
            self.apply_strip_silence(ui_time);
        } else if close {
            self.strip_silence = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::Project;

    const RATE: u32 = 48_000;

    /// A two-bar clip at 120 BPM: 1 s of tone, 1.5 s of hiss, 1 s of tone, 0.5 s of hiss.
    fn take() -> (Project, u64, u64, SilenceMap) {
        let mut project = crate::empty_project();
        project.transport.bpm = 120.0;
        let track = project.add_track("Vocal").unwrap();
        let clip = project
            .add_audio_clip(track, "Vocal", "vocal.wav", 3_840, 2 * 3_840)
            .unwrap();
        let mut left = Vec::with_capacity(4 * RATE as usize);
        for i in 0..4 * RATE as usize {
            let t = i as f32 / RATE as f32;
            let tone = (t < 1.0) || (2.5..3.5).contains(&t);
            let hiss = 0.001 * ((i * 7_919 % 1_000) as f32 / 500.0 - 1.0);
            left.push(if tone {
                0.4 * (t * 440.0 * std::f32::consts::TAU).sin()
            } else {
                hiss
            });
        }
        let map = SilenceMap::new(RATE, left.clone(), left);
        (project, track, clip, map)
    }

    #[test]
    fn plan_keeps_the_tones_and_removes_the_hiss() {
        let (project, track, clip, map) = take();
        let clip = project.audio_clip(track, clip).unwrap();
        let tempo = project.tempo_map();
        let settings = SilenceSettings {
            keep_before_ms: 0.0,
            keep_after_ms: 0.0,
            ..SilenceSettings::default()
        };
        let plan = plan(&map, settings, clip, &tempo).unwrap();
        // 1920 ticks per second at 120 BPM.
        assert_eq!(plan.keep, vec![3_840..5_760, 8_640..10_560]);
        assert_eq!(plan.removed, vec![5_760..8_640, 10_560..11_520]);
        assert!((plan.removed_secs - 2.0).abs() < 1e-9);
        assert!((plan.clip_secs - 4.0).abs() < 1e-9);
    }

    #[test]
    fn plan_explains_when_there_is_nothing_to_do() {
        let (project, track, clip, map) = take();
        let clip = project.audio_clip(track, clip).unwrap();
        let tempo = project.tempo_map();
        let hiss: Vec<f32> = (0..4 * RATE as usize)
            .map(|i| 0.001 * ((i * 7_919 % 1_000) as f32 / 500.0 - 1.0))
            .collect();
        let hiss = SilenceMap::new(RATE, hiss.clone(), hiss);
        assert_eq!(
            plan(&hiss, SilenceSettings::default(), clip, &tempo),
            Err(NoPlan::AllQuiet)
        );
        let long_gaps = SilenceSettings {
            min_silence_ms: 2_000.0,
            keep_after_ms: 500.0,
            ..SilenceSettings::default()
        };
        assert_eq!(
            plan(&map, long_gaps, clip, &tempo),
            Err(NoPlan::NothingQuiet)
        );
    }

    #[test]
    fn kept_ranges_cover_every_loud_sample_under_a_tempo_change() {
        let (mut project, track, clip, map) = take();
        project.tempo_points = vec![daw_core::TempoPoint {
            tick: 5_000,
            bpm: 97.0,
        }];
        let tempo = project.tempo_map();
        let clip = project.audio_clip(track, clip).unwrap();
        let settings = SilenceSettings {
            keep_before_ms: 0.0,
            keep_after_ms: 0.0,
            ..SilenceSettings::default()
        };
        let plan = plan(&map, settings, clip, &tempo).unwrap();
        let first = tempo.tick_to_sample(clip.start_tick, RATE);
        for region in map.regions(settings) {
            let (a, b) = (first + region.start as u64, first + region.end as u64);
            assert!(plan.keep.iter().any(|keep| {
                tempo.tick_to_sample(keep.start, RATE) <= a
                    && tempo.tick_to_sample(keep.end, RATE) >= b
            }));
        }
    }

    fn rms_db(samples: &[f32]) -> f64 {
        let energy: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        let rms = (energy / samples.len().max(1) as f64).sqrt();
        if rms > 0.0 {
            20.0 * rms.log10()
        } else {
            f64::NEG_INFINITY
        }
    }

    /// Renders the capture take before and after Strip Silence through the
    /// export engine and checks every removed gap is digital silence and
    /// every kept part is sample-identical away from its 2 ms edge fades.
    /// Set `OVERDAW_STRIP_EVIDENCE_DIR` to keep the WAVs and print the table.
    #[test]
    fn exported_audio_is_silent_in_the_gaps_and_unchanged_elsewhere() {
        let temp = tempfile::tempdir().unwrap();
        let dir = std::env::var_os("OVERDAW_STRIP_EVIDENCE_DIR")
            .map_or_else(|| temp.path().to_path_buf(), std::path::PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        let take = crate::capture::vocal_take(RATE);
        let source = dir.join("vocal-take.wav");
        daw_engine::write_recording_wav(&source, RATE, &take).unwrap();

        let mut project = crate::empty_project();
        project.transport.bpm = 120.0;
        let track = project.add_track("Vocal").unwrap();
        project.tracks.retain(|t| t.id == track);
        let bar = project.transport.time_signature.ticks_per_bar();
        // 8 s at 120 BPM is 4 bars, starting at bar 2 (2 s in).
        let clip_id = project
            .add_audio_clip(track, "Vocal", source.to_string_lossy(), bar, 4 * bar)
            .unwrap();
        let sig = project.transport.time_signature;
        project.transport.loop_region = daw_core::LoopRegion::bars(0, 6, sig, true);
        let tempo = project.tempo_map();
        let clip = project.audio_clip(track, clip_id).unwrap().clone();
        let decoded = daw_engine::decode_audio_file(&source).unwrap();
        let map = analyse(project.clone(), track, clip.clone(), decoded, RATE).unwrap();
        let settings = SilenceSettings::default();
        let plan = plan(&map, settings, &clip, &tempo).unwrap();

        let mut stripped = project.clone();
        let pieces = stripped
            .keep_audio_ranges(track, clip_id, &plan.keep)
            .unwrap();
        assert_eq!(pieces.len(), plan.keep.len());

        let config = daw_engine::ExportConfig {
            sample_rate: RATE,
            format: daw_engine::WavFormat::Float32,
            range: daw_engine::ExportRange::LoopRegion,
            tail_secs: 0.0,
            dither: false,
            ..Default::default()
        };
        let render = |project: &Project, name: &str| {
            let path = dir.join(name);
            let _ = std::fs::remove_file(&path);
            daw_engine::export_project_to_wav(project, &path, config).unwrap();
            daw_engine::decode_audio_file(&path).unwrap()
        };
        let before = render(&project, "before-strip.wav");
        let after = render(&stripped, "after-strip.wav");
        assert_eq!(before.frame_count(), after.frame_count());
        let (b, a) = (before.left_slice(), after.left_slice());
        let sample = |tick: u64| tempo.tick_to_sample(tick, RATE) as usize;
        let edge = (RATE as usize * 3).div_ceil(1000);
        let mut rows = Vec::new();
        for gap in &plan.removed {
            let (from, to) = (sample(gap.start), sample(gap.end));
            assert!(
                a[from..to].iter().all(|&s| s == 0.0),
                "gap {gap:?} is not silent"
            );
            assert!(after.right_slice()[from..to].iter().all(|&s| s == 0.0));
            rows.push((
                "removed",
                from,
                to,
                rms_db(&b[from..to]),
                rms_db(&a[from..to]),
                0.0,
            ));
        }
        for keep in &plan.keep {
            let (from, to) = (sample(keep.start), sample(keep.end));
            let inner = from + edge..to - edge;
            let diff = b[inner.clone()]
                .iter()
                .zip(&a[inner.clone()])
                .map(|(x, y)| (x - y).abs())
                .fold(0.0_f32, f32::max);
            assert!(diff <= 1e-6, "kept {keep:?} differs by {diff}");
            rows.push((
                "kept",
                from,
                to,
                rms_db(&b[from..to]),
                rms_db(&a[from..to]),
                diff,
            ));
        }
        // The largest sample-to-sample step at any new clip edge stays at
        // the size of the room noise, so no edge clicks.
        let mut worst_step = 0.0_f32;
        for keep in &plan.keep {
            for at in [sample(keep.start), sample(keep.end)] {
                for i in at.saturating_sub(edge)..(at + edge).min(a.len() - 1) {
                    worst_step = worst_step.max((a[i + 1] - a[i]).abs());
                }
            }
        }
        assert!(worst_step < 0.01, "edge step {worst_step}");
        if std::env::var_os("OVERDAW_STRIP_EVIDENCE_DIR").is_some() {
            rows.sort_by_key(|row| row.1);
            let secs = |s: usize| s as f64 / f64::from(RATE);
            eprintln!("| part | from s | to s | before RMS dBFS | after RMS dBFS | max diff |");
            for (kind, from, to, rb, ra, diff) in rows {
                eprintln!(
                    "| {kind} | {:.3} | {:.3} | {rb:.1} | {ra:.1} | {diff:.1e} |",
                    secs(from),
                    secs(to)
                );
            }
            eprintln!(
                "removed {:.3} s of {:.3} s; worst edge step {worst_step:.5}; whole-file RMS before {:.1} dBFS, after {:.1} dBFS",
                plan.removed_secs,
                plan.clip_secs,
                rms_db(b),
                rms_db(a)
            );
        }
    }

    fn wait_for_analysis(app: &mut DawApp) {
        for _ in 0..500 {
            app.update_strip_silence();
            if !app.strip_silence_measuring() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("analysis did not finish");
    }

    #[test]
    fn apply_is_one_undo_step_and_closes_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        let take = crate::capture::vocal_take(RATE);
        let path = dir.path().join("take.wav");
        daw_engine::write_recording_wav(&path, RATE, &take).unwrap();
        let track = app.project.add_track("Vocal").unwrap();
        let bar = app.project.transport.time_signature.ticks_per_bar();
        let clip = app
            .project
            .add_audio_clip(track, "Vocal", path.to_string_lossy(), bar, 4 * bar)
            .unwrap();
        app.audio_cache
            .insert(path.clone(), daw_engine::decode_audio_file(&path).unwrap());
        app.selected_track_id = Some(track);
        app.selected_clip = Some(SelectedClip::Audio(clip));
        let before = app.project.clone();

        app.open_strip_silence(0.0);
        wait_for_analysis(&mut app);
        let removed = app.timeline.strip_preview.clone().unwrap().removed;
        assert_eq!(removed.len(), 4, "head, two gaps and tail");
        assert_eq!(app.project, before, "the preview changes nothing");

        app.apply_strip_silence(0.0);
        assert!(app.strip_silence.is_none());
        let pieces = &app.project.track(track).unwrap().audio_clips;
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0].id, clip);
        assert_eq!(app.timeline.selection.len(), 3);
        for gap in &removed {
            assert!(
                pieces
                    .iter()
                    .all(|p| p.end_tick() <= gap.start || p.start_tick >= gap.end)
            );
        }
        let after = app.project.clone();

        app.perform_undo(0.0);
        assert_eq!(app.project, before);
        app.perform_redo(0.0);
        assert_eq!(app.project, after);
    }

    #[test]
    fn panel_closes_when_the_selection_moves_and_refuses_linked_tracks() {
        let mut app = DawApp::new();
        let track = app.project.add_track("Vocal").unwrap();
        let clip = app
            .project
            .add_audio_clip(track, "Vocal", "missing.wav", 0, 3_840)
            .unwrap();
        app.selected_track_id = Some(track);
        app.selected_clip = Some(SelectedClip::Audio(clip));
        app.open_strip_silence(0.0);
        let open = app.strip_silence.as_ref().unwrap();
        assert!(
            matches!(open.analysis, Analysis::Failed(_)),
            "missing media is explained"
        );
        app.selected_clip = None;
        app.update_strip_silence();
        assert!(app.strip_silence.is_none());

        app.project.track_mut(track).unwrap().edit_group = 1;
        app.selected_clip = Some(SelectedClip::Audio(clip));
        app.open_strip_silence(0.0);
        assert!(app.strip_silence.is_none());
    }
}
