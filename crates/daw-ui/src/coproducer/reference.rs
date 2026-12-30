//! Read-only, level-matched listening against an explicitly selected library export.
//! Rendering at the reference's native rate avoids a second lossy sample-rate conversion.
use super::*;
use crate::plugin_worker::{McpBounce, mcp_bounce_controlled};
use daw_core::Command;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

struct Pair {
    voices: [Arc<DecodedAudio>; 2],
    report: Value,
}
pub(super) struct Reference {
    blind: Option<bool>,
    revealed: bool,
    revision: (u64, u64),
    range: [u64; 2],
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Pair, String>>,
    result: Option<Result<Pair, String>>,
}
impl Reference {
    pub(super) fn is_blind(&self) -> bool {
        self.blind.is_some()
    }
    pub(super) fn revealed_choice(&self) -> Option<&'static str> {
        self.blind
            .filter(|_| self.revealed)
            .map(|swap| if swap { "reference" } else { "current mix" })
    }
    pub(super) fn preparing(&self) -> bool {
        self.result.is_none()
    }
    pub(super) fn poll(&mut self) {
        if self.result.is_none() {
            match self.rx.try_recv() {
                Ok(v) => self.result = Some(v),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = Some(Err("Reference worker stopped".into()))
                }
            }
        }
    }
}
impl Drop for Reference {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}
/// Decode only the reference frames that line up with `range`, with one
/// spare frame. Returns the frames, where they start in the file and how many
/// the window needs.
fn reference_window(
    project: &Project,
    path: &Path,
    offset: Option<f64>,
    range: [u64; 2],
    cancel: &AtomicBool,
) -> Result<(Arc<DecodedAudio>, usize, usize), String> {
    // A reference of any length works: only the listening window is decoded.
    if cancel.load(Ordering::Relaxed) {
        return Err("Comparison stopped".into());
    }
    let rate = daw_engine::audio_file::audio_file_sample_rate(path)
        .map_err(|e| format!("Reference: {e}"))?;
    if !daw_engine::STANDARD_SAMPLE_RATES.contains(&rate) {
        return Err(format!(
            "Use a reference at one of the native export rates: {:?}",
            daw_engine::STANDARD_SAMPLE_RATES
        ));
    }
    let tempo = project.tempo_map();
    let first = tempo.tick_to_sample(range[0], rate);
    let count = usize::try_from(tempo.tick_to_sample(range[1], rate).saturating_sub(first))
        .map_err(|_| "Window too long")?;
    let first = usize::try_from(first).map_err(|_| "Reference position out of range")?;
    let at = offset.map_or(first, |secs| (secs * f64::from(rate)).round() as usize);
    if count == 0 || count > rate as usize * 30 {
        return Err("Choose a window up to 30 seconds".into());
    }
    // One spare frame: the bounce may round one frame longer than `count`.
    let reference = daw_engine::audio_file::decode_audio_file_window(path, at as u64, count + 1)
        .map_err(|e| format!("Reference: {e}"))?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Comparison stopped".into());
    }
    if reference.sample_rate != rate {
        return Err("Reference: the sample rate changed while decoding".into());
    }
    if reference.frame_count() < count {
        return Err("The reference does not cover this window. Choose fewer bars or an earlier reference_start_seconds.".into());
    }
    Ok((reference, at, count))
}
fn revision_path(origin: &Path, file: &str) -> Result<PathBuf, String> {
    if !file.ends_with(".overdaw.json") || file.contains(['/', '\\', ':']) || file.trim() != file {
        return Err("Use a sibling project filename ending in .overdaw.json".into());
    }
    let parent = origin
        .parent()
        .ok_or("Save this song first")?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let candidate = parent
        .join(file)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if candidate.parent() != Some(parent.as_path()) || !candidate.is_file() {
        return Err("Choose a saved revision in this project's folder".into());
    }
    Ok(candidate)
}

fn revision_end_tick(map: &daw_core::TempoMap, exclusive_frame: u64, rate: u32) -> u64 {
    // Half-open listening interval: do not score a new attack on the next
    // downbeat. Only round upward when the nearest tick falls short of the
    // required frame count (the two arrangements can have different tempos).
    let nearest = map.sample_to_tick(exclusive_frame, rate);
    if map.tick_to_sample(nearest, rate) < exclusive_frame {
        nearest.saturating_add(1)
    } else {
        nearest
    }
}

fn revision_pair(
    project: Project,
    origin: Option<PathBuf>,
    file: &str,
    offset: Option<f64>,
    range: [u64; 2],
    cancel: &AtomicBool,
) -> Result<Pair, String> {
    let path = revision_path(origin.as_deref().ok_or("Save this project first")?, file)?;
    let mut revision = Project::load_from_file(&path).map_err(|e| e.to_string())?;
    daw_mcp::analysis::jobs::require_native(&revision)?;
    daw_save::resolve_paths(&mut revision, &path);
    let rate = 48000;
    let tempo = project.tempo_map();
    let length = tempo
        .tick_to_sample(range[1], rate)
        .saturating_sub(tempo.tick_to_sample(range[0], rate));
    if length == 0 || length > 30 * u64::from(rate) {
        return Err("Choose a window of up to 30 seconds".into());
    }
    let map = revision.tempo_map();
    let from = offset.unwrap_or_else(|| tempo.tick_to_seconds(range[0]));
    if from > 86400. {
        return Err("Revision offset exceeds one day".into());
    }
    let start = map.sample_to_tick((from * rate as f64).round() as u64, rate);
    let first = map.tick_to_sample(start, rate);
    let end = revision_end_tick(&map, first + length, rate);
    if map.tick_to_sample(revision.sections_end_tick(), rate) < first + length {
        return Err("Revision does not cover the selected time".into());
    }
    revision.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: start,
        end_tick: end,
    };
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let wav = dir.path().join("revision.wav");
    let args = json!({"range":"loop","format":"float32","output_path":wav,"sample_rate":rate,"analyze_tracks":false,"musical_review":true,"tail_secs":0.});
    let report = mcp_bounce_controlled(
        McpBounce {
            project: revision,
            origin: Some(path),
            args: args.as_object().unwrap().clone(),
        },
        Some(cancel),
    )?;
    if report["partial"] == true || report["latency_capped"] == true {
        return Err("Incomplete revision render".into());
    }
    let mut pair = prepare(project, origin, wav, Some(0.), range, cancel)?;
    pair.report["reference_start_seconds"] = json!(first as f64 / rate as f64);
    pair.report["revision_file"] = json!(file);
    pair.report["revision_score"] = report["musical_review"]["musicianship"].clone();
    Ok(pair)
}
fn prepare(
    mut project: Project,
    origin: Option<PathBuf>,
    path: PathBuf,
    offset: Option<f64>,
    range: [u64; 2],
    cancel: &AtomicBool,
) -> Result<Pair, String> {
    let (reference, at, count) = reference_window(&project, &path, offset, range, cancel)?;
    let rate = reference.sample_rate;
    let available = reference.frame_count();
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let output = temp.path().join("current.wav");
    project.transport.loop_region = daw_core::LoopRegion {
        enabled: true,
        start_tick: range[0],
        end_tick: range[1],
    };
    let args = json!({"output_path":output,"format":"float32","range":"loop","sample_rate":rate,"tail_secs":0.0,"analyze_tracks":false,"musical_review":true});
    let report = mcp_bounce_controlled(
        McpBounce {
            project,
            origin,
            args: args.as_object().unwrap().clone(),
        },
        Some(cancel),
    )?;
    if report["partial"] == true || report["latency_capped"] == true {
        return Err(
            "Incomplete current mix; check missing media or capped plug-in latency.".into(),
        );
    }
    let current = daw_engine::audio_file::decode_audio_file_limited(&output, rate as usize * 30)
        .map_err(|e| e.to_string())?;
    // Require identical lengths/rates to preserve the playback cursor when switching.
    let frames = current.frame_count();
    if current.sample_rate != rate
        || frames == 0
        || frames.abs_diff(count) > 1
        || available < frames
    {
        return Err("Current and reference windows do not align".into());
    }
    let reference = Arc::new(DecodedAudio::from_channels(
        rate,
        reference.left_slice()[..frames].to_vec(),
        reference.right_slice()[..frames].to_vec(),
        vec![],
    ));
    let mut pair = match_pair(current, reference, range, at)?;
    pair.report["current_score"] = report["musical_review"]["musicianship"].clone();
    Ok(pair)
}
fn match_pair(
    left: Arc<DecodedAudio>,
    right: Arc<DecodedAudio>,
    range: [u64; 2],
    at: usize,
) -> Result<Pair, String> {
    let a = daw_mcp::analysis::analyze_decoded_audio(&left, None);
    let b = daw_mcp::analysis::analyze_decoded_audio(&right, None);
    if a.rms_dbfs <= -90. || b.rms_dbfs <= -90. {
        return Err("One side is silent; choose an audible listening window".into());
    }
    let (metric, levels) = match (a.integrated_lufs, b.integrated_lufs) {
        (Some(x), Some(y)) => ("integrated_lufs", [x, y]),
        _ => ("rms_dbfs", [a.rms_dbfs, b.rms_dbfs]),
    };
    let target = levels[0].min(levels[1]);
    let gains = levels.map(|x| (target - x).min(0.));
    let diff = daw_mcp::analysis::comparison::delta(
        &json!(a),
        &json!(b),
        [gains[0] as f64, gains[1] as f64],
    );
    let report = json!({"status":"ready","range_ticks":range,"reference_minus_current":diff,
        "current_texture":daw_mcp::analysis::comparison::texture(&left),"reference_texture":daw_mcp::analysis::comparison::texture(&right),"reference_start_seconds":at as f64/f64::from(left.sample_rate),"frames":left.frame_count(),"sample_rate":left.sample_rate,
        "match_metric":metric,"target_level":target,"current":{"original":a,"applied_gain_db":gains[0]},"reference":{"original":b,"applied_gain_db":gains[1]},
        "scope":"Snapshot of the selected listening window. Level matching only attenuates the monitor; no project or source is edited."});
    Ok(Pair {
        voices: [
            audition::attenuate(&left, f64::from(gains[0])),
            audition::attenuate(&right, f64::from(gains[1])),
        ],
        report,
    })
}
impl DawApp {
    fn reference_playing(&self) -> bool {
        self.coproducer
            .reference
            .as_ref()
            .and_then(|r| r.result.as_ref()?.as_ref().ok())
            .is_some_and(|p| {
                p.voices
                    .iter()
                    .any(|a| self.audio.preview_voice.ptr_eq(&Arc::downgrade(a)))
            })
    }
    pub(super) fn stop_reference(&mut self) {
        if self.reference_playing() {
            self.send_command(Command::PreviewAudio(None))
        }
        self.coproducer.reference = None;
    }
    pub(super) fn compare_reference(
        &mut self,
        ctx: &egui::Context,
        args: &Value,
    ) -> Result<Value, String> {
        let action = args["action"].as_str().ok_or("action required")?;
        if action == "stop" {
            self.stop_reference();
            return Ok(json!({"status":"stopped"}));
        }
        if matches!(
            action,
            "prepare" | "current" | "reference" | "a" | "b" | "save_report"
        ) {
            self.coproducer_mutation_guard()?;
        }
        let rev = (self.doc.generation, self.edits.history().revision());
        if action == "prepare" {
            if self.recording.session.is_some()
                || self.recording.is_finalizing()
                || self.transport.playing_target(&self.project.transport)
            {
                return Err("Pause playback and finish recording before comparing".into());
            }
            let revision_file = args["revision_file"].as_str().map(str::to_owned);
            if revision_file.is_some() == args.get("sample_path").is_some() {
                return Err("Supply exactly one revision_file or sample_path".into());
            }
            let blind = if args["blind"] == true {
                Some(
                    daw_mcp::generate_session_token()
                        .map_err(|e| e.to_string())?
                        .as_bytes()[0]
                        >= b'8',
                )
            } else {
                None
            };
            let vocals = args["reference_has_vocals"] == true;
            let path = if revision_file.is_some() {
                PathBuf::new()
            } else {
                PathBuf::from(
                    self.coproducer
                        .memory
                        .timeline_sample_path(args.as_object().ok_or("Expected arguments")?)?,
                )
            };
            let meter = self.project.signature_map();
            let from = args
                .get("start")
                .map(|v| daw_mcp::music::parse_position(v, &meter))
                .transpose()?
                .unwrap_or_else(|| meter.bar_tick(meter.bar_index(self.transport.playhead_tick)));
            let bars = args["bars"].as_i64().unwrap_or(2);
            if !(1..=8).contains(&bars) {
                return Err("Choose 1 to 8 bars".into());
            }
            let range = [from, meter.shift_bars(from, bars)];
            let offset = args
                .get("reference_start_seconds")
                .map(|v| {
                    v.as_f64()
                        .filter(|x| x.is_finite() && *x >= 0.)
                        .ok_or("reference_start_seconds must be finite and non-negative")
                })
                .transpose()?;
            // Capture the same live plug-in parameters as an ordinary audition.
            let ui_time = self.last_ui_time;
            DawAppMcpAdapter { app: self, ui_time }.prepare_preview()?;
            let project = self.project.clone();
            let origin = self.doc.path.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&cancel);
            let (tx, rx) = mpsc::channel();
            let wake = ctx.clone();
            self.stop_reference();
            std::thread::Builder::new()
                .name("coproducer-reference".into())
                .spawn(move || {
                    let mut result=if let Some(file)=revision_file{
                        revision_pair(project,origin,&file,offset,range,&flag)
                    }else{prepare(project, origin, path, offset, range, &flag)};
                    if let Ok(pair)=&mut result{
                        pair.report["reference_has_vocals"]=json!(vocals);
                        if pair.report.get("revision_file").is_none(){pair.report["reference_kind"]=json!("library_audio");}
                    }
                    if let Ok(pair)=&mut result&&vocals{
                        pair.report["vocal_context"]=json!("Reference includes vocals. Midrange, level, transient density and stereo differences include that performance. No vocal subtraction or instrumental target is inferred.");
                    }
                    let _=tx.send(result);
                    wake.request_repaint();
                })
                .map_err(|e| e.to_string())?;
            self.coproducer.reference = Some(Reference {
                blind,
                revealed: false,
                revision: rev,
                range,
                cancel,
                rx,
                result: None,
            });
            return Ok(json!({"status":"preparing","range_ticks":range}));
        }
        let playing = self.reference_playing();
        if action == "stop_playback" {
            if playing {
                self.send_command(Command::PreviewAudio(None))
            }
            return Ok(json!({"playing":false}));
        }
        let r = self
            .coproducer
            .reference
            .as_mut()
            .ok_or("Prepare a reference comparison first")?;
        if r.revision != rev {
            self.stop_reference();
            return Ok(
                json!({"status":"stale","reason":"The song changed. Prepare a fresh comparison."}),
            );
        }
        r.poll();
        let Some(result) = &r.result else {
            return Ok(json!({"status":"preparing","range_ticks":r.range}));
        };
        if action == "reveal" && r.blind.is_some() {
            r.revealed = true;
        }
        if matches!(action, "status" | "reveal") {
            return Ok(match result {
                Ok(_) if r.blind.is_some() && !r.revealed => {
                    json!({"status":"ready","blind":true,"choices":["a","b"]})
                }
                Ok(p) => {
                    let mut report = p.report.clone();
                    if let Some(swap) = r.blind {
                        report["a_is"] = json!(if swap { "reference" } else { "current" });
                    }
                    report
                }
                Err(e) => json!({"status":"failed","reason":e}),
            });
        }
        let p = result.as_ref().map_err(Clone::clone)?;
        if action == "save_report" {
            if r.blind.is_some() && !r.revealed {
                return Err("Reveal the blind pair before saving measurements".into());
            }
            let origin = self.doc.path.as_deref().ok_or("Save this song first")?;
            let mut report = p.report.clone();
            report["current_file"] = json!(origin.file_name().and_then(|n| n.to_str()));
            report["a_is"] = json!(r.revealed_choice());
            report["scope"] = json!(
                "Historical listening snapshot. The current side includes unsaved edits at preparation time. Recheck linked media before using this as a new baseline."
            );
            let name = format!(
                "OverDAW-comparison-{}.json",
                daw_mcp::generate_session_token().map_err(|e| e.to_string())?
            );
            let path = origin.with_file_name(name);
            daw_core::file_io::write_atomically(
                &path,
                &serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?,
                false,
            )
            .map_err(|e| e.to_string())?;
            return Ok(json!({"status":"saved","path":path}));
        }
        let index = match action {
            "a" | "b" if r.blind.is_some() => usize::from((action == "b") ^ r.blind.unwrap()),
            "current" if r.blind.is_none() || r.revealed => 0,
            "reference" if r.blind.is_none() || r.revealed => 1,
            _ => return Err("Unknown reference action".into()),
        };
        let voice = Arc::clone(&p.voices[index]);
        if self.recording.session.is_some()
            || self.recording.is_finalizing()
            || self.transport.playing_target(&self.project.transport)
        {
            return Err("Pause playback and finish recording before listening".into());
        }
        if self.audio.engine.is_none() {
            return Err("Audio engine offline".into());
        }
        self.stop_sample_preview();
        self.send_command(if playing {
            Command::SwitchPreview(voice)
        } else {
            Command::PreviewAudio(Some(voice))
        });
        Ok(json!({"playing":action,"aligned_switch":playing,"level_matched":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_frame_collects_finished_reference_without_a_status_request() {
        let ctx = egui::Context::default();
        let mut app = DawApp::new();
        app.coproducer.enabled = true;
        app.ensure_coproducer_at(&ctx, || None);
        app.coproducer.read_only = false;
        let (tx, rx) = mpsc::channel();
        app.coproducer.reference = Some(Reference {
            blind: None,
            revealed: false,
            revision: (0, 0),
            range: [0, 100],
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
            result: None,
        });
        assert!(app.coproducer.reference.as_ref().unwrap().preparing());
        tx.send(Err("test result".into())).unwrap();
        app.poll_coproducer(&ctx, 10.);
        let r = app.coproducer.reference.as_ref().unwrap();
        assert!(!r.preparing());
        assert!(matches!(r.result.as_ref(),Some(Err(e)) if e=="test result"));
    }
    #[test]
    fn a_reference_longer_than_any_decode_limit_still_compares_its_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.wav");
        let mut w = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..4 * 48000 {
            let v = (6000. * (i as f32 * 0.05).sin()) as i16;
            w.write_sample(v).unwrap();
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        // Claim a data chunk far longer than the old whole-file limit, as a
        // long high-rate master would. Only the window may be read.
        let mut bytes = std::fs::read(&path).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap();
        bytes[data + 4..data + 8].copy_from_slice(&0xF000_0000_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&0xF100_0000_u32.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        let project = Project::demo_4bar();
        let (window, at, count) = reference_window(
            &project,
            &path,
            Some(1.0),
            [0, 3840],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((at, count), (48000, 96000));
        assert_eq!(window.frame_count(), count + 1);
        let full = daw_engine::audio_file::decode_audio_file_limited(&path, 28_800_000);
        assert!(
            full.is_err(),
            "a whole-file decode refuses a reference this long"
        );
    }
    #[test]
    fn saved_revision_scores_only_the_sounded_ticks() {
        let rate = 48_000;
        let meter = daw_core::TempoMap::new(
            113.,
            &[daw_core::TempoPoint {
                tick: 9600,
                bpm: 79.,
            }],
        );
        // Bar 3 starts with a new phrase. The native self-comparison must
        // not count that downbeat on just the saved revision's side.
        let edge = meter.tick_to_sample(9600, rate);
        assert_eq!(revision_end_tick(&meter, edge, rate), 9600);
        assert_eq!(revision_end_tick(&meter, edge - 1, rate), 9600);
        assert_eq!(revision_end_tick(&meter, edge + 1, rate), 9601);
        // Different-tempo sibling: the audio still needs enough frames to
        // span the requested seconds, and no later MIDI onset belongs in it.
        for last_frame in edge.saturating_sub(120)..=edge + 120 {
            let end = revision_end_tick(&meter, last_frame, rate);
            assert!(meter.tick_to_sample(end - 1, rate) < last_frame);
            assert!(meter.tick_to_sample(end, rate) >= last_frame);
        }
    }

    #[test]
    fn revision_scope_and_blind_controls() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("v7.overdaw.json");
        std::fs::write(&path, b"{}").unwrap();
        assert!(revision_path(&path, "v7.overdaw.json").is_ok());
        assert!(revision_path(&path, "../v7.overdaw.json").is_err());
        let mut app = DawApp::new();
        let (_tx, rx) = mpsc::channel();
        let x = Arc::new(DecodedAudio::from_channels(
            48000,
            vec![0.1; 5000],
            vec![0.1; 5000],
            vec![],
        ));
        let pair = match_pair(x.clone(), x, [0, 100], 0).unwrap();
        app.coproducer.reference = Some(Reference {
            blind: Some(true),
            revealed: false,
            revision: (app.doc.generation, app.edits.history().revision()),
            range: [0, 100],
            cancel: Arc::default(),
            rx,
            result: Some(Ok(pair)),
        });
        let ctx = egui::Context::default();
        let hidden = app
            .compare_reference(&ctx, &json!({"action":"status"}))
            .unwrap();
        assert_eq!(hidden["blind"], true);
        assert!(hidden.get("current").is_none());
        app.doc.path = Some(path.clone());
        app.coproducer.read_only = false;
        assert!(
            app.compare_reference(&ctx, &json!({"action":"save_report"}))
                .is_err()
        );
        let shown = app
            .compare_reference(&ctx, &json!({"action":"reveal"}))
            .unwrap();
        assert_eq!(shown["a_is"], "reference");
        let saved = app
            .compare_reference(&ctx, &json!({"action":"save_report"}))
            .unwrap();
        let historical: Value =
            serde_json::from_slice(&std::fs::read(saved["path"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(historical["a_is"], "reference");
        assert_eq!(historical["current_file"], "v7.overdaw.json");
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
    }
    #[test]
    fn save_as_ends_the_previous_files_reference_only_after_commit() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("Original.overdaw.json");
        let fork = dir.path().join("New mix.overdaw.json");
        let occupied = dir.path().join("Already there.overdaw.json");
        std::fs::write(&occupied, b"keep me").unwrap();
        let mut app = DawApp::new();
        app.save_project_as(original.clone(), false, false, 0.);
        assert!(app.poll_pending_save(true, 0.));
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        app.coproducer.read_only = false;
        let ctx = egui::Context::default();
        let (_tx, rx) = mpsc::channel();
        let voice = Arc::new(DecodedAudio::from_channels(
            48_000,
            vec![0.2; 5000],
            vec![0.2; 5000],
            vec![],
        ));
        let flag = Arc::new(AtomicBool::new(false));
        app.coproducer.reference = Some(Reference {
            blind: Some(false),
            revealed: true,
            revision: (app.doc.generation, app.edits.history().revision()),
            range: [0, 120],
            cancel: flag.clone(),
            rx,
            result: Some(match_pair(voice.clone(), voice, [0, 120], 0)),
        });
        // Neither a plain save nor a refused new destination changes file scope.
        app.save_project_or_pick(false, 1.);
        assert!(app.poll_pending_save(true, 1.));
        app.save_project_as(occupied.clone(), false, false, 2.);
        app.poll_pending_save(true, 2.);
        assert_eq!(app.doc.path.as_ref(), Some(&original));
        assert_eq!(std::fs::read(occupied).unwrap(), b"keep me");
        assert_eq!(
            app.compare_reference(&ctx, &json!({"action":"status"}))
                .unwrap()["status"],
            "ready"
        );
        assert!(!flag.load(Ordering::Relaxed));
        // The same undo revision can survive Save As. Its old comparison must not.
        app.save_project_as(fork.clone(), false, false, 3.);
        assert!(app.poll_pending_save(true, 3.));
        assert_eq!(app.doc.path.as_ref(), Some(&fork));
        assert!(
            app.compare_reference(&ctx, &json!({"action":"save_report"}))
                .is_err(),
            "never file a review of the previous song under the new filename"
        );
        assert!(flag.load(Ordering::Relaxed));
        assert!(app.coproducer.reference.is_none());
    }

    #[test]
    fn aligned_reference_levels_match_without_amplification_or_edits() {
        let tone = |a: f32| {
            let s: Vec<_> = (0..48000)
                .map(|i| a * (400. * std::f32::consts::TAU * (i as f32 / 48000.)).sin())
                .collect();
            Arc::new(DecodedAudio::from_channels(48000, s.clone(), s, vec![]))
        };
        let a = tone(0.7);
        let b = tone(0.175);
        let pair = match_pair(a.clone(), b.clone(), [0, 960], 0).unwrap();
        assert_eq!(pair.report["match_metric"], "integrated_lufs");
        assert!(pair.report["current"]["applied_gain_db"].as_f64().unwrap() < -11.9);
        assert_eq!(pair.report["reference"]["applied_gain_db"], 0.);
        let am = daw_mcp::analysis::analyze_decoded_audio(&pair.voices[0], None);
        let bm = daw_mcp::analysis::analyze_decoded_audio(&pair.voices[1], None);
        assert!((am.integrated_lufs.unwrap() - bm.integrated_lufs.unwrap()).abs() <= 0.11);
        assert_eq!(a.frame_count(), pair.voices[1].frame_count());
        assert!(Arc::ptr_eq(&b, &pair.voices[1]));
        assert!(match_pair(a, tone(0.), [0, 960], 0).is_err());
    }
}
