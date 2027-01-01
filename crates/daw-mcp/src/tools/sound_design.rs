//! Explicit asset creation. No project edit until the existing mapping tools are used.
use super::*;
use daw_engine::audio_edit::{self, AudioEdit};
use daw_plugins::dsp::{Noise, Svf};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
const MAX: usize = 4_000_000;
pub(crate) fn schema() -> Value {
    let span = |min: f64, max: f64| json!({"type":"number","minimum":min,"maximum":max});
    let tick = json!({"type":"integer","minimum":0});
    json!({
        "action":{"type":"string","enum":["start","status","cancel"]},"job_id":{"type":"string"},
        "sources":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string"}},
        "track_id":{"type":"integer","minimum":1},"start_tick":tick,"end_tick":tick,
        "trim_start_ms":span(0.,120000.),"trim_end_ms":span(0.,120000.),
        "fade_in_ms":span(0.,10000.),"fade_out_ms":span(0.,10000.),
        "reverse":{"type":"boolean"},"pitch_semitones":span(-24.,24.),"stretch":span(0.125,8.),
        "pitch_end_semitones":span(-24.,24.),"drift_cents":span(0.,200.),"wow_cents":span(0.,200.),"flutter_cents":span(0.,100.),
        "grain_ms":span(5.,500.),"scatter_ms":span(0.,2000.),"seed":{"type":"integer","minimum":0,"maximum":4294967295u64},
        "bits":{"type":"integer","minimum":2,"maximum":24},"rate_divisor":{"type":"integer","minimum":1,"maximum":64},
        "lowpass_hz":span(20.,20000.),"q":span(0.2,12.),"slice":{"type":"boolean"},"sensitivity":span(0.,1.),
        "max_slices":{"type":"integer","minimum":1,"maximum":16}
    })
}
pub(super) struct Task {
    id: String,
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Value, String>>,
    result: Option<Result<Value, String>>,
}
impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
pub(super) fn request(
    host: &mut impl LiveHostBackend,
    a: &Map<String, Value>,
) -> Result<Value, String> {
    let action = a["action"].as_str().ok_or("action required")?;
    let path = host
        .project_path()
        .ok_or("Save the project before creating a sample")?
        .to_owned();
    if action != "start" {
        let t = host
            .memory()
            .design
            .as_mut()
            .filter(|t| {
                t.path == path && a.get("job_id").and_then(Value::as_str) == Some(t.id.as_str())
            })
            .ok_or("Unknown sound design job")?;
        if a.len() != 2 {
            return Err("Supply only action and job_id".into());
        }
        if action == "cancel" {
            t.cancel.store(true, Ordering::Release);
        }
        if t.result.is_none() {
            t.result = match t.rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Sound design worker stopped".into())),
            };
        }
        let Some(result) = t.result.clone() else {
            return Ok(json!({"status":"pending","job_id":t.id}));
        };
        let result = result?;
        host.memory().remember_sample_search(&result);
        return Ok(result);
    }
    if let Some(e) = host.edit_blocker() {
        return Err(e);
    }
    if host
        .memory()
        .design
        .as_ref()
        .is_some_and(|t| t.result.is_none())
    {
        return Err("Poll the outstanding sound design job first".into());
    }
    if a.contains_key("sources") == a.contains_key("track_id") || a.contains_key("job_id") {
        return Err("Supply sources OR track_id, without job_id".into());
    }
    if let Some(paths) = a.get("sources").and_then(Value::as_array) {
        if a.contains_key("start_tick") || a.contains_key("end_tick") {
            return Err("Use trim_start_ms and trim_end_ms for files".into());
        }
        for name in paths {
            host.memory()
                .timeline_sample_path(json!({"sample_path":name}).as_object().unwrap())?;
        }
    } else {
        host.prepare_preview()?;
        crate::analysis::jobs::require_native(host.project())?;
    }
    let p = host.project().clone();
    let id = crate::generate_session_token().map_err(|e| e.to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let origin = path.clone();
    let args = Value::Object(a.clone());
    let job = id.clone();
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("overdaw-sound-design".into())
        .spawn(move || {
            let _ = tx.send(create(p, &origin, &args, &job, &flag));
        })
        .map_err(|e| e.to_string())?;
    host.memory().design = Some(Task {
        id: id.clone(),
        path,
        cancel,
        rx,
        result: None,
    });
    Ok(json!({"job_id":id,"status":"pending"}))
}
fn check(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Acquire) {
        Err("Sound design cancelled".into())
    } else {
        Ok(())
    }
}
fn create(
    mut p: Project,
    path: &Path,
    a: &Value,
    id: &str,
    flag: &AtomicBool,
) -> Result<Value, String> {
    // Match prepare_for_save's lexical folder. On Windows canonicalize()
    // adds a verbatim prefix that would defeat project-relative remapping.
    if !path.is_file() {
        return Err("Save the project before creating a sample".into());
    }
    let parent = std::path::absolute(path)
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("Missing project folder")?
        .to_owned();
    let scratch = tempfile::Builder::new()
        .prefix("OverDAW-take-")
        .tempdir_in(&parent)
        .map_err(|e| e.to_string())?;
    let mut recipe = a.clone();
    let source = if let Some(track) = a["track_id"].as_u64() {
        let start = a["start_tick"].as_u64().ok_or("start_tick required")?;
        let end = a["end_tick"].as_u64().ok_or("end_tick required")?;
        if start >= end
            || p.tempo_map().tick_to_seconds(end) > 86400.
            || p.tempo_map()
                .tick_to_sample(end, 48000)
                .saturating_sub(p.tempo_map().tick_to_sample(start, 48000))
                > MAX as u64
        {
            return Err("Use a nonempty range of up to 4M frames".into());
        }
        if p.track(track).is_none_or(|t| t.is_vca()) {
            return Err("Select a track or bus".into());
        }
        daw_save::resolve_paths(&mut p, path);
        p.transport.loop_region = daw_core::LoopRegion {
            enabled: true,
            start_tick: start,
            end_tick: end,
        };
        let raw = scratch.path().join("source.wav");
        // This recipe requests an isolated stem, not a measurement of the
        // currently auditioned mix. An unrelated solo must not silently
        // turn the chosen source into an empty instrument. The stem path
        // still respects explicit mutes on contributors to a selected bus.
        let summary = daw_engine::export_tracks_to_wav(
            &p,
            &raw,
            daw_engine::ExportConfig {
                format: daw_engine::WavFormat::Float32,
                dither: false,
                range: daw_engine::ExportRange::LoopRegion,
                tail_secs: 0.,
                ..Default::default()
            },
            daw_engine::ExportOptions {
                project_path: Some(path),
                cancel: Some(flag),
                ..Default::default()
            },
            &[track],
        )
        .map_err(|e| e.to_string())?;
        if summary.latency_capped || !summary.omissions.is_empty() {
            return Err("Incomplete render. Check media and latency.".into());
        }
        recipe["rendered_input"] = json!("source.wav");
        daw_engine::audio_file::decode_audio_file_limited(&raw, MAX).map_err(|e| e.to_string())?
    } else {
        let files = a["sources"].as_array().ok_or("sources required")?;
        let mut left = vec![];
        let mut right = vec![];
        let mut rate = 0;
        let mut budget = MAX;
        for (i, file) in files.iter().enumerate() {
            check(flag)?;
            let file = Path::new(file.as_str().ok_or("Expected file path")?);
            if !file.is_file() || budget == 0 {
                return Err("Expected a regular source within the 4M frame budget".into());
            }
            let audio = daw_engine::audio_file::decode_audio_file_limited(file, budget)
                .map_err(|e| e.to_string())?;
            budget -= audio.frame_count();
            if i == 0 {
                rate = audio.sample_rate;
            }
            if rate != audio.sample_rate {
                return Err("Layer files must share a sample rate".into());
            }
            if let Ok(rel) = file.strip_prefix(&parent)
                && rel
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                recipe["sources"][i] = json!(rel.to_string_lossy().replace('\\', "/"));
            }
            left.resize(left.len().max(audio.frame_count()), 0f32);
            right.resize(left.len(), 0f32);
            for (dest, src) in [
                (&mut left, audio.left_slice()),
                (&mut right, audio.right_slice()),
            ] {
                for (x, y) in dest.iter_mut().zip(src) {
                    *x += *y / files.len() as f32;
                }
            }
        }
        Arc::new(DecodedAudio::from_channels(rate, left, right, vec![]))
    };
    let rate = source.sample_rate;
    let frame = |key: &str| {
        a[key]
            .as_f64()
            .map(|ms| (ms * rate as f64 / 1000.).round() as usize)
    };
    let start = frame("trim_start_ms").unwrap_or(0);
    let end = frame("trim_end_ms")
        .unwrap_or(source.frame_count())
        .min(source.frame_count());
    if start >= end {
        return Err("Trim window is empty".into());
    }
    let mut cuts = vec![start];
    let markers = audio_edit::detect_transients_in_range(
        &source,
        start..end,
        a["sensitivity"].as_f64().unwrap_or(0.5) as f32,
    );
    if a["slice"] == true {
        cuts.extend(
            markers
                .iter()
                .copied()
                .filter(|&i| i > start + rate as usize / 100 && i < end),
        );
    }
    cuts.push(end);
    let mut samples = vec![];
    let mut used = 0;
    for (i, span) in cuts
        .windows(2)
        .take(a["max_slices"].as_u64().unwrap_or(16) as usize)
        .enumerate()
    {
        check(flag)?;
        let audio = process(&source, span[0], span[1] - span[0], a, MAX - used)?;
        used += audio.frame_count();
        let name = format!("articulation-{:02}.wav", i + 1);
        let file = scratch.path().join(&name);
        daw_engine::write_audio_buffer_wav(&file, &audio).map_err(|e| e.to_string())?;
        samples.push(json!({"path":file,"file":name,"source_frames":span,"frames":audio.frame_count(),"timeline_eligible":true}));
    }
    check(flag)?;
    let metadata = json!({"version":1,"recipe":recipe,"sample_rate":rate,"outputs":samples.iter().map(|s|json!({"file":s["file"],"source_frames":s["source_frames"]})).collect::<Vec<_>>()});
    std::fs::write(
        scratch.path().join("recipe.json"),
        serde_json::to_vec_pretty(&metadata).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    let folder = scratch.keep();
    Ok(
        json!({"status":"complete","job_id":id,"samples":samples,"sample_rate":rate,"transient_frames":markers,"recipe_path":folder.join("recipe.json")}),
    )
}

fn process(
    source: &DecodedAudio,
    start: usize,
    len: usize,
    a: &Value,
    budget: usize,
) -> Result<DecodedAudio, String> {
    let n = |key: &str, default: f64| a[key].as_f64().unwrap_or(default);
    let count = (len as f64 * n("stretch", 1.)).round() as usize;
    if count == 0 || count > budget {
        return Err("Processed samples exceed the frame budget or are empty".into());
    }
    let rate = source.sample_rate;
    let base = audio_edit::process_audio_window(
        source,
        start,
        len,
        count,
        AudioEdit {
            reverse: a["reverse"] == true,
            normalize: false,
            pitch_semitones: n("pitch_semitones", 0.) as f32,
        },
    )
    .map_err(|e| e.to_string())?;
    let frames = |k| n(k, 0.) * rate as f64 / 1000.;
    let mut rng = Noise::new(n("seed", 1.) as u32);
    // A zero offset makes the two grain heads identical. Bypass them
    // entirely: their wrapping sampler must not replay an exhausted
    // one-shot when the caller explicitly turns scatter off.
    let grain = if a["scatter_ms"].as_f64() == Some(0.) {
        0
    } else if a.get("grain_ms").is_some() {
        frames("grain_ms").round() as usize
    } else if a.get("scatter_ms").is_some() {
        (rate as usize / 20).max(1)
    } else {
        0
    };
    let scatter = if a.get("scatter_ms").is_some() {
        frames("scatter_ms")
    } else {
        grain as f64 / 2.
    };
    let (mut left, mut right) = (vec![0f32; count], vec![0f32; count]);
    let mut filters = [Svf::new(
        n("lowpass_hz", 20000.) as f32,
        n("q", 0.707) as f32,
        rate as f32,
    ); 2];
    let mut pos = 0.;
    let mut drift = 0.;
    let mut shift = [0.; 2];
    let step = n("rate_divisor", 1.) as usize;
    let filtering = a["lowpass_hz"].is_number();
    let quant = 2f32.powi(n("bits", 24.) as i32 - 1);
    let attack = frames("fade_in_ms");
    let release = frames("fade_out_ms");
    let mut held = [0.; 2];
    let tau = std::f64::consts::TAU;
    for (i, (l, r)) in left.iter_mut().zip(&mut right).enumerate() {
        let time = i as f64 / rate as f64;
        if i % (rate as usize / 8).max(1) == 0 {
            drift = rng.sample() as f64 * n("drift_cents", 0.);
        }
        let cents = drift
            + n("wow_cents", 0.) * (tau * 0.65 * time).sin()
            + n("flutter_cents", 0.) * (tau * 7.1 * time).sin()
            + 100. * n("pitch_end_semitones", 0.) * i as f64 / count as f64;
        let fade = if attack > 0. {
            (i as f64 / attack).min(1.)
        } else {
            1.
        } * if release > 0. {
            ((count - 1 - i) as f64 / release).min(1.)
        } else {
            1.
        };
        let hop = (grain / 2).max(1);
        let weight = if grain > 0 {
            if i % hop == 0 {
                shift = [shift[1], rng.sample() as f64 * scatter];
            }
            0.5 - 0.5 * (std::f64::consts::PI * (i % hop) as f64 / hop as f64).cos()
        } else {
            0.
        };
        for (c, src) in [base.left_slice(), base.right_slice()]
            .into_iter()
            .enumerate()
        {
            let sample = |x: f64| {
                if grain == 0 && x >= count as f64 {
                    return 0.;
                }
                let x = x.rem_euclid(count as f64);
                let j = x as usize;
                src[j] + (src[(j + 1).min(count - 1)] - src[j]) * x.fract() as f32
            };
            // The cutoff is expressed in Hz at the original sample rate. Advance
            // the filter every frame, then sample-and-hold its output for color.
            let latch = i % step == 0;
            if latch || filtering {
                let mut v = sample(pos + shift[0]) * (1. - weight as f32)
                    + sample(pos + shift[1]) * weight as f32;
                if filtering {
                    v = filters[c].process(v).low;
                }
                if latch {
                    held[c] = if a["bits"].is_number() {
                        (v * quant).round() / quant
                    } else {
                        v
                    };
                }
            }
        }
        *l = held[0] * fade as f32;
        *r = held[1] * fade as f32;
        pos += 2f64.powf(cents / 1200.);
    }
    Ok(DecodedAudio::from_channels(rate, left, right, vec![]))
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestHost;
    use super::*;
    fn design(h: &mut TestHost, mut args: Value) -> Value {
        args["action"] = json!("start");
        let job = call_tool(h, "sound_design", &args).unwrap();
        for _ in 0..6000 {
            let result = call_tool(
                h,
                "sound_design",
                &json!({"action":"status","job_id":job["job_id"]}),
            )
            .unwrap();
            if result["status"] == "complete" {
                return result;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("sample worker timeout")
    }
    fn source(h: &mut TestHost, path: &Path) {
        h.memory()
            .remember_sample_search(&json!({"samples":[{"path":path,"timeline_eligible":true}]}));
    }
    #[test]
    fn zero_scatter_does_not_wrap_an_exhausted_repitch_or_perturb_its_prefix() {
        let rate = 8000;
        let n = 4000;
        let left = (0..n).map(|i| (i as f32 * 0.19).sin() * 0.51).collect();
        let right = (0..n).map(|i| (i as f32 * 0.31).cos() * 0.42).collect();
        let source = DecodedAudio::from_channels(rate, left, right, vec![]);
        let recipe = json!({"pitch_end_semitones": 12.0});
        let plain = process(&source, 0, n, &recipe, n).unwrap();
        // The rising playhead consumes the non-looping source in < 85% of
        // the requested output duration. The rest of the articulation is silent.
        let tail = n * 17 / 20;
        assert!(plain.left_slice()[tail..].iter().all(|&s| s == 0.0));
        for grain in [None, Some(50.0)] {
            let mut zero = recipe.clone();
            zero["scatter_ms"] = json!(0.0);
            if let Some(ms) = grain {
                zero["grain_ms"] = json!(ms);
            }
            let out = process(&source, 0, n, &zero, n).unwrap();
            assert!(
                out.left_slice()[tail..].iter().all(|&s| s == 0.0)
                    && out.right_slice()[tail..].iter().all(|&s| s == 0.0),
                "turning scatter off must not reintroduce the start after source exhaustion"
            );
            assert_eq!(plain.left_slice(), out.left_slice());
            assert_eq!(plain.right_slice(), out.right_slice());
        }
        // Specifying a grain without a scatter amount intentionally defaults
        // to half a grain; a nonzero amount still takes the granular path.
        for amount in [None, Some(3.0)] {
            let mut granular = recipe.clone();
            granular["grain_ms"] = json!(50.0);
            if let Some(ms) = amount {
                granular["scatter_ms"] = json!(ms);
            }
            let out = process(&source, 0, n, &granular, n).unwrap();
            assert!(out.left_slice()[tail..].iter().any(|s| s.abs() > 0.1));
        }
    }
    #[test]
    fn sound_design_lowpass_cutoff_does_not_move_with_sample_hold() {
        let n = 4800;
        let rate = 48000;
        let l = (0..n)
            .map(|i| (i as f32 * std::f32::consts::TAU * 1900.0 / rate as f32).sin() * 0.5)
            .collect::<Vec<_>>();
        let r = (0..n)
            .map(|i| (i as f32 * std::f32::consts::TAU * 850.0 / rate as f32).cos() * 0.36)
            .collect::<Vec<_>>();
        let src = DecodedAudio::from_channels(rate, l, r, vec![]);
        let filter = process(&src, 0, n, &json!({"lowpass_hz":3000.0,"q":0.707}), n).unwrap();
        for div in [1, 4, 7] {
            let both = process(
                &src,
                0,
                n,
                &json!({"lowpass_hz":3000.0,"q":0.707,"rate_divisor":div}),
                n,
            )
            .unwrap();
            let bare = process(&src, 0, n, &json!({"rate_divisor":div}), n).unwrap();
            for (filtered, combined, original, hold) in [
                (
                    filter.left_slice(),
                    both.left_slice(),
                    src.left_slice(),
                    bare.left_slice(),
                ),
                (
                    filter.right_slice(),
                    both.right_slice(),
                    src.right_slice(),
                    bare.right_slice(),
                ),
            ] {
                for i in 0..n {
                    let last = i / div * div;
                    assert_eq!(combined[i], filtered[last], "divisor {div}, frame {i}");
                    assert_eq!(hold[i], original[last], "unfiltered control at frame {i}");
                }
            }
        }
    }
    #[test]
    fn sound_design_analyzes_only_the_selected_trim_for_slicing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.overdaw.json");
        let mut h = TestHost::default();
        h.project_path = Some(path.clone());
        h.project.save_to_file(&path).unwrap();
        let run = |h: &mut TestHost, preroll: f32, name: &str| {
            let sample = dir.path().join(name);
            let mut data = vec![0.; 48_000];
            for frame in [14_500, 22_000, 31_000] {
                data[frame] = 0.025;
            }
            // The trim contains the exact same three quiet attacks in both files.
            data[1_000] = preroll;
            data[40_000] = preroll;
            daw_engine::write_audio_buffer_wav(
                &sample,
                &DecodedAudio::from_channels(48_000, data.clone(), data, vec![]),
            )
            .unwrap();
            source(h, &sample);
            let result = design(
                h,
                json!({"sources":[sample],"slice":true,"trim_start_ms":250,"trim_end_ms":750}),
            );
            let ranges: Vec<_> = result["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["source_frames"].clone())
                .collect();
            (result["transient_frames"].clone(), ranges)
        };
        let quiet = run(&mut h, 0., "silence-outside.wav");
        let loud = run(&mut h, 0.9, "attacks-outside.wav");
        assert_eq!(loud, quiet);
        assert_eq!(quiet.1.len(), 4);
        assert_eq!(quiet.1[0][0], 12_000);
        assert_eq!(quiet.1[3][1], 36_000);
        for (marker, expected) in quiet
            .0
            .as_array()
            .unwrap()
            .iter()
            .zip([14_500, 22_000, 31_000])
        {
            assert!(marker.as_u64().unwrap().abs_diff(expected) < 128);
        }
    }

    #[test]
    fn isolated_track_and_bus_resampling_ignore_unrelated_solo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Nickel Orchard Rain.overdaw.json");
        let mut h = TestHost::default();
        h.project.tracks.clear();
        h.project_path = Some(path.clone());
        let selected = h.project.add_track("Silver laths").unwrap();
        let muted_member = h.project.add_track("Quiet shade").unwrap();
        let guide = h.project.add_track("Far lamps").unwrap();
        let bus = h.project.add_group_track("Orchard").unwrap();
        for (id, pitch) in [(selected, 65), (muted_member, 76), (guide, 48)] {
            let clip = h.project.add_clip(id, "Original", 0, 1920).unwrap();
            h.project.add_note(id, clip, pitch, 96, 0, 1600).unwrap();
        }
        assert!(h.project.set_output_bus(selected, Some(bus)));
        assert!(h.project.set_output_bus(muted_member, Some(bus)));
        h.project.track_mut(muted_member).unwrap().muted = true;
        h.project.save_to_file(&path).unwrap();
        let capture = |h: &mut TestHost, target| {
            let job = design(
                h,
                json!({"track_id":target,"start_tick":480,"end_tick":960}),
            );
            daw_engine::decode_audio_file(Path::new(job["samples"][0]["path"].as_str().unwrap()))
                .unwrap()
        };
        let same = |a: &DecodedAudio, b: &DecodedAudio| {
            a.left_slice() == b.left_slice() && a.right_slice() == b.right_slice()
        };
        let track_ref = capture(&mut h, selected);
        let bus_ref = capture(&mut h, bus);
        assert!(track_ref.left_slice().iter().any(|x| x.abs() > 0.01));
        assert!(bus_ref.left_slice().iter().any(|x| x.abs() > 0.001));
        h.project.track_mut(guide).unwrap().solo = true;
        let before = h.project.clone();
        assert!(
            same(&track_ref, &capture(&mut h, selected)),
            "an unrelated solo silenced the selected recording"
        );
        assert!(
            same(&bus_ref, &capture(&mut h, bus)),
            "an unrelated solo silenced the selected submix"
        );
        assert!(h.project == before, "resampling must not edit the mixer");
        h.project.track_mut(muted_member).unwrap().muted = false;
        assert!(
            !same(&bus_ref, &capture(&mut h, bus)),
            "an explicitly muted bus member must stay excluded until unmuted"
        );
    }

    #[test]
    fn deterministic_recipe_preserves_input_and_maps_to_instrument() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.overdaw.json");
        let mut h = TestHost::default();
        h.project_path = Some(path.clone());
        h.project.save_to_file(&path).unwrap();
        let sample = dir.path().join("click.wav");
        let mut data = vec![0.; 24000];
        for n in [1100, 9400, 18800] {
            data[n] = 0.8;
        }
        daw_engine::write_audio_buffer_wav(
            &sample,
            &DecodedAudio::from_channels(48000, data.clone(), data, vec![]),
        )
        .unwrap();
        let original = std::fs::read(&sample).unwrap();
        source(&mut h, &sample);
        let cuts = design(
            &mut h,
            json!({"sources":[sample],"slice":true,"sensitivity":1.}),
        );
        assert!(cuts["samples"].as_array().unwrap().len() >= 3);
        let args = json!({"sources":[sample,sample],"reverse":true,"grain_ms":20,"scatter_ms":3,"seed":91,"wow_cents":20,"rate_divisor":2,"bits":12,"lowpass_hz":8000,"fade_out_ms":25});
        let a = design(&mut h, args.clone());
        let b = design(&mut h, args);
        let read = |v: &Value| std::fs::read(v["samples"][0]["path"].as_str().unwrap()).unwrap();
        assert_eq!(read(&a), read(&b));
        assert_ne!(read(&a), original);
        assert_eq!(original, std::fs::read(&sample).unwrap());
        assert!(Path::new(a["recipe_path"].as_str().unwrap()).is_file());
        let track = h.project.tracks[0].id;
        call_tool(
            &mut h,
            "mount_plugin",
            &json!({"track":track,"plugin":"sampler"}),
        )
        .unwrap();
        let proposal=call_tool(&mut h,"load_sampler_instrument",&json!({"track_id":track,"sample_path":a["samples"][0]["path"],"root_note":"C4","play_mode":"gated"})).unwrap();
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":proposal["preview_id"]}),
        )
        .unwrap();
        let saved = daw_save::paths::prepare_for_save(&h.project, &path);
        let refs = daw_engine::sample_refs::project_sample_paths(&saved);
        assert!(
            refs.iter()
                .any(|s| s.starts_with("OverDAW-take-") && s.ends_with("articulation-01.wav")),
            "{refs:?}"
        );
        let recipe: Value =
            serde_json::from_slice(&std::fs::read(a["recipe_path"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(
            recipe["recipe"]["sources"][0],
            sample.file_name().unwrap().to_str().unwrap()
        );
        saved.save_to_file(&path).unwrap();
        let restored = Project::load_from_file(&path).unwrap();
        let bounce = |p: &Project| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("mix.wav");
            let args = json!({"output_path":file,"format":"float32","range":"loop","analyze_tracks":false});
            let mut p = p.clone();
            p.transport.loop_region.end_tick = 960;
            let report =
                bounce_and_analyze_project(&p, Some(&path), args.as_object().unwrap()).unwrap();
            assert!(report["mix"]["peak_amplitude"].as_f64().unwrap() > 0.);
            std::fs::read(file).unwrap()
        };
        assert_eq!(bounce(&h.project), bounce(&restored));
    }
    #[test]
    #[ignore = "Requires a temporary copy of a reference project and the deck recording"]
    fn local_reference_project() {
        let path = PathBuf::from(std::env::var_os("OVERDAW_REFERENCE_COPY").unwrap());
        let deck = path.with_file_name("deck.wav");
        let mut h = TestHost::default();
        h.project = Project::load_from_file(&path).unwrap();
        h.project_path = Some(path);
        source(&mut h, &deck);
        let cuts = design(
            &mut h,
            json!({"sources":[deck],"slice":true,"sensitivity":0.85,"max_slices":8,"fade_in_ms":1,"fade_out_ms":10}),
        );
        assert!(cuts["samples"].as_array().unwrap().len() >= 3);
        let key = design(
            &mut h,
            json!({"sources":[deck],"trim_start_ms":1360,"trim_end_ms":1880,"pitch_semitones":7,"lowpass_hz":1700,"q":6,"fade_out_ms":90}),
        );
        let chord = h
            .project
            .tracks
            .iter()
            .find(|t| t.name.contains("strings"))
            .unwrap()
            .id;
        let bus = h
            .project
            .tracks
            .iter()
            .find(|t| t.name.contains("beat bus"))
            .unwrap()
            .id;
        let section = h
            .project
            .sections()
            .into_iter()
            .find(|s| s.name.to_lowercase().contains("hook"))
            .expect("hook section");
        let texture = design(
            &mut h,
            json!({"track_id":chord,"start_tick":section.start_tick,"end_tick":section.start_tick+3840,"stretch":3,"wow_cents":25,"grain_ms":80,"scatter_ms":70,"seed":22}),
        );
        let take = design(
            &mut h,
            json!({"track_id":bus,"start_tick":section.start_tick,"end_tick":section.end_tick.min(section.start_tick+7680),"reverse":true,"grain_ms":120,"scatter_ms":40,"pitch_semitones":-5,"seed":53}),
        );
        let rack = h.project.add_track("Articulations").unwrap();
        let lead = h.project.add_track("Mechanical lead").unwrap();
        call_tool(
            &mut h,
            "mount_plugin",
            &json!({"track":rack,"plugin":"drum_rack","params":{"Variation count":3}}),
        )
        .unwrap();
        for i in 0..3 {
            call_tool(
                &mut h,
                "load_drum_rack_pad",
                &json!({"track":rack,"pad":i,"sample_path":cuts["samples"][i]["path"]}),
            )
            .unwrap();
        }
        call_tool(
            &mut h,
            "mount_plugin",
            &json!({"track":lead,"plugin":"sampler"}),
        )
        .unwrap();
        let edit=call_tool(&mut h,"load_sampler_instrument",&json!({"track_id":lead,"sample_path":key["samples"][0]["path"],"root_note":"C4","play_mode":"gated"})).unwrap();
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":edit["preview_id"]}),
        )
        .unwrap();
        // Exercise both mapped instruments and the actual detector path. The
        // edited project lives in the disposable directory under a new name.
        for (track, pitch) in [(rack, 36), (lead, 60)] {
            let clip = h.project.add_clip(track, "Test notes", 0, 3840).unwrap();
            for i in 0..4 {
                h.project
                    .add_note(track, clip, pitch, 100, 480 * i, 300)
                    .unwrap();
            }
        }
        let proposal=call_tool(&mut h,"stage_mix",&json!({"workflow":"duck","trigger_track":rack,"target_track":lead,"frequency_hz":[250,400],"lookahead_ms":5})).unwrap();
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":proposal["preview_id"]}),
        )
        .unwrap();
        h.project.transport.loop_region.enabled = true;
        h.project.transport.loop_region.start_tick = 0;
        h.project.transport.loop_region.end_tick = 3840;
        let filename = format!(
            "test-{}.overdaw.json",
            crate::generate_session_token().unwrap()
        );
        let save = h.project_path.as_ref().unwrap().with_file_name(filename);
        daw_save::paths::prepare_for_save(&h.project, &save)
            .save_to_file(&save)
            .unwrap();
        let reopened = Project::load_from_file(&save).unwrap();
        let bounce = |project: &Project| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("test.wav");
            let args = json!({"range":"loop","format":"float32","analyze_tracks":false,"output_path":file,"tail_secs":0.});
            let result =
                bounce_and_analyze_project(project, Some(&save), args.as_object().unwrap())
                    .unwrap();
            assert_eq!(result["partial"], false);
            std::fs::read(file).unwrap()
        };
        let a = bounce(&h.project);
        assert!(
            a == bounce(&reopened),
            "saved project changed the loop render"
        );
        println!(
            "Reopened the reference project with mapped samples + 5 ms dynamic EQ matched {} bytes",
            a.len()
        );
        for v in [&cuts, &key, &texture, &take] {
            let audio =
                daw_engine::decode_audio_file(Path::new(v["samples"][0]["path"].as_str().unwrap()))
                    .unwrap();
            assert!(audio.left_slice().iter().any(|x| x.abs() > 0.00001));
            println!(
                "{} outputs, {} frames in first",
                v["samples"].as_array().unwrap().len(),
                audio.frame_count()
            );
        }
    }
}
