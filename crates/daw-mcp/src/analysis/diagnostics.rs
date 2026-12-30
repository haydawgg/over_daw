//! Narrow-band listening cues. Retain bounded window summaries, never full stems.
use super::*;
use std::collections::HashMap;
pub(super) const N: usize = 16;
pub(super) const EDGES: [u32; N + 1] = [
    20, 45, 70, 100, 150, 200, 250, 320, 400, 500, 800, 1200, 2000, 3500, 6000, 10000, 20000,
];

pub(super) fn sections(p: &Project, bounds: (u64, u64), a: &DecodedAudio) -> Value {
    let tempo = p.tempo_map();
    let at = |tick| tempo.tick_to_sample(tick, a.sample_rate);
    let frame = |t| (at(t).saturating_sub(at(bounds.0)) as usize).min(a.frame_count());
    let mut last = None;
    let mut rows = vec![];
    for s in p
        .sections()
        .into_iter()
        .filter(|s| s.start_tick < bounds.1 && s.end_tick > bounds.0)
        .take(128)
    {
        let (x, y) = (s.start_tick.max(bounds.0), s.end_tick.min(bounds.1));
        let (lo, hi) = (frame(x), frame(y));
        if hi <= lo {
            continue;
        }
        let (l, r) = (&a.left_slice()[lo..hi], &a.right_slice()[lo..hi]);
        let power = l
            .iter()
            .zip(r)
            .map(|(&a, &b)| f64::from(a).powi(2) + f64::from(b).powi(2))
            .sum::<f64>()
            / (2. * l.len() as f64);
        let db = round1(10. * power.max(1e-12).log10() as f32);
        let bands = compute_spectral_balance(a.sample_rate, l, r, Some(64));
        let diff=last.map(|(level,bass):(f32,f32)|json!({"rms_db":round1(db-level),"bass_points":round1(bands.bass_60_250_hz_pct-bass)}));
        last = Some((db, bands.bass_60_250_hz_pct));
        rows.push(json!({"name":s.name,"range_ticks":[x,y],"song_seconds":[tempo.tick_to_seconds(x),tempo.tick_to_seconds(y)],"rms_dbfs":db,"balance":bands,"change_from_previous":diff}));
    }
    json!(rows)
}

impl SpectrumWindow {
    fn live(&self) -> bool {
        self.activity != 0 && self.power > 1e-6
    }
    fn db(&self) -> f32 {
        10. * self.power.max(1e-12).log10() as f32
    }
    fn crest(&self) -> f32 {
        amp_to_db(self.peak) - self.db()
    }
    fn dominant(&self) -> usize {
        (0..N)
            .max_by(|&a, &b| self.narrow[a].total_cmp(&self.narrow[b]))
            .unwrap()
    }
}
struct Cue<'a> {
    kind: &'static str,
    ids: Vec<u64>,
    first: &'a SpectrumWindow,
    last: &'a SpectrumWindow,
    band: Option<usize>,
    evidence: Value,
    listen: &'static str,
    priority: u8,
}

pub(super) fn inspect(
    p: &Project,
    bounds: (u64, u64),
    rate: u32,
    map: &HashMap<u64, Vec<SpectrumWindow>>,
) -> Value {
    let mut ids: Vec<_> = map.keys().copied().collect();
    ids.sort_unstable();
    let mut cues = vec![];
    let mut profiles = vec![];
    let tempo = p.tempo_map();
    let meter = p.signature_map();
    let base = tempo.tick_to_sample(bounds.0, rate);
    let seconds = |n: usize| tempo.tick_to_seconds(bounds.0) + n as f64 / f64::from(rate);
    let tick = |n: usize| {
        tempo
            .sample_to_tick(base + n as u64, rate)
            .clamp(bounds.0, bounds.1)
    };
    let mut comparisons = 0;
    let mut contrast = vec![];
    for (i, &id) in ids.iter().enumerate() {
        let windows = &map[&id];
        let Some(track) = p.track(id) else {
            continue;
        };
        let live: Vec<_> = windows.iter().filter(|w| w.live()).collect();
        if live.is_empty() {
            continue;
        }
        let n = live.len() as f32;
        let avg = |f: fn(&SpectrumWindow) -> f32| live.iter().map(|w| f(w)).sum::<f32>() / n;
        let voice = |w: &SpectrumWindow| w.narrow[10..14].iter().sum::<f32>() * w.mid_ratio;
        let first = live[0];
        let last = live[live.len() - 1];
        let mut profile = [0f32; N];
        for w in &live {
            for (a, b) in profile.iter_mut().zip(w.narrow) {
                *a += b / n;
            }
        }
        let mut peaks = std::collections::BTreeSet::new();
        let mut attacks = HashMap::<u64, usize>::new();
        for (at, key) in live.iter().filter_map(|w| w.attack) {
            if peaks.insert(at) {
                *attacks.entry(key).or_default() += 1;
            }
        }
        profiles.push(json!({"track_id":id,"attack_peaks":peaks.len(),"max_identical_peak_segments":attacks.values().max(),
            "attack_scope":"Exact 5 ms stereo matches at sampled high-crest peaks. Processing and velocity can obscure reuse.","active_windows":live.len(),"sampled_windows":windows.len(),
            "center_vocal_band_pct":round1(100.*avg(voice)),"side_power_pct":round1(100.*(1.-avg(|w|w.mid_ratio))),
            "mean_active_band_pct":profile.map(|b|round1(100.*b)),
            "dominant_band_changes":live.windows(2).filter(|w|w[0].dominant()!=w[1].dominant()).count(),
            "first_last_ticks":[tick(first.start),tick(last.start+last.len)]}));
        let mut single = |kind, w: &SpectrumWindow, band, evidence, listen, priority| {
            // Re-resolve through the slice so the cue borrows the source windows.
            let at = windows.partition_point(|v| v.start < w.start);
            cues.push(Cue {
                kind,
                ids: vec![id],
                first: &windows[at],
                last: &windows[at],
                band,
                evidence,
                listen,
                priority,
            });
        };
        if let Some(w) = live
            .iter()
            .copied()
            .filter(|w| w.mid_ratio < 0.22)
            .min_by(|a, b| a.mid_ratio.total_cmp(&b.mid_ratio))
        {
            single(
                "mono_loss",
                w,
                None,
                json!({"mono_loss_db":round1(-10.*w.mid_ratio.max(1e-12).log10())}),
                "Check this layer in mono. Listen for a disappearing center before narrowing it.",
                3,
            );
        }
        if let Some(w) = live
            .iter()
            .copied()
            .filter(|w| {
                w.peak > 0.16 && w.crest() > 13. && w.narrow[12..].iter().sum::<f32>() > 0.5
            })
            .max_by(|a, b| a.peak.total_cmp(&b.peak))
        {
            single(
                "harsh_transient",
                w,
                // A low fundamental can be the strongest single band even
                // when the combined bright bands triggered this finding.
                (12..N).max_by(|&a, &b| w.narrow[a].total_cmp(&w.narrow[b])),
                json!({"crest_db":round1(w.crest()),"peak_dbfs":round1(amp_to_db(w.peak)),"above_2khz_pct":round1(100.*w.narrow[12..].iter().sum::<f32>())}),
                "Does this bright attack stick out? Keep it if the grit is intentional.",
                2,
            );
        }
        if let Some(k) = (5..N).find(|&k| profile[k] > 0.82 && n >= 8.) {
            let w = live.iter().find(|w| w.narrow[k] > 0.82).unwrap();
            single(
                "narrow_resonance",
                w,
                Some(k),
                json!({"mean_band_pct":round1(profile[k]*100.),"active_windows":n}),
                "Check persistent ringing. A sustained pitched note can give this same reading.",
                1,
            );
        }
        if track.is_return() || track.is_group() {
            if track
                .clap_effects
                .iter()
                .any(|e| e.plugin_id == daw_plugins::REVERB_ID && !e.bypassed)
                && n > 8.
                && n > 0.85 * windows.len() as f32
                && avg(|w| w.db()) > -32.
            {
                single(
                    "reverb_buildup",
                    last,
                    None,
                    json!({"active_pct":round1(n*100./windows.len() as f32),"mean_active_dbfs":round1(avg(|w|w.db()))}),
                    "The reverb bus stays active. Check whether the decay fills intended pauses.",
                    1,
                );
            }
            continue;
        }
        for &other in &ids[..i] {
            if p.track(other).is_none_or(|t| t.is_group() || t.is_return()) {
                continue;
            }
            let b = &map[&other];
            let mut best = None;
            let mut run = 0;
            let mut band = 0;
            let mut similarity = 0.;
            let mut shared = 0;
            for (j, (x, y)) in windows.iter().zip(b).enumerate() {
                if !x.live() || !y.live() || x.start != y.start || x.activity & y.activity == 0 {
                    run = 0;
                    continue;
                }
                shared += 1;
                // Measure the strongest common band while computing similarity,
                // not the dominant band of whichever source has the higher ID.
                let mut k = 0;
                let mut common_share = 0.;
                let mut window_similarity = 0.;
                for (band_index, (a, b)) in x.narrow.iter().zip(y.narrow).enumerate() {
                    let overlap = a.min(b);
                    window_similarity += overlap;
                    if overlap > common_share {
                        k = band_index;
                        common_share = overlap;
                    }
                }
                similarity += window_similarity;
                let delta = (x.db() - y.db()).abs();
                if common_share < 0.32
                    || delta > 9.
                    || x.crest().max(y.crest()) > 12.
                    || (x.activity & y.activity).count_ones() < 2
                {
                    run = 0;
                    continue;
                }
                if run > 0 && (k != band || windows[j - 1].start + windows[j - 1].len < x.start) {
                    run = 0;
                }
                band = k;
                run += 1;
                let start = &windows[j + 1 - run];
                let duration = (x.start + x.len - start.start) as f64 / f64::from(rate);
                if duration >= 0.35
                    && best.is_none_or(|(old, ..): (f64, usize, usize, usize, f32)| duration > old)
                {
                    best = Some((duration, j + 1 - run, j, k, delta));
                }
            }
            comparisons += 1;
            if shared > 0 {
                contrast.push((round1(100. * similarity / shared as f32), id, other, shared));
            }
            if let Some((duration, start, end, k, delta)) = best {
                let names =
                    format!("{} {}", track.name, p.track(other).unwrap().name).to_lowercase();
                let (kind, listen) = match k {
                    0..=3
                        if (names.contains("kick") || names.contains("drum"))
                            && (names.contains("bass") || names.contains("808")) =>
                    {
                        (
                            "kick_bass_interaction",
                            "Check if the kick stays distinct from the sustained bass. Keep a deliberate blend.",
                        )
                    }
                    4..=8 => (
                        "low_mid_congestion",
                        "Listen for lost definition where these layers share low mids.",
                    ),
                    10..=13 if windows[end].mid_ratio > 0.65 && b[end].mid_ratio > 0.65 => (
                        "vocal_space",
                        "Both layers occupy the center. Check room for the voice in context.",
                    ),
                    _ => (
                        "sustained_overlap",
                        "Check whether these layers obscure each other or reinforce the same sound.",
                    ),
                };
                let is_bass = |name: &str| {
                    let name = name.to_lowercase();
                    name.contains("808") || name.contains("bass")
                };
                let is_voice = |name: &str| name.to_lowercase().contains("vocal");
                let left_target = if kind == "kick_bass_interaction" {
                    is_bass(&track.name)
                } else if is_voice(&track.name) != is_voice(&p.track(other).unwrap().name) {
                    !is_voice(&track.name)
                } else {
                    windows[end].power > b[end].power
                };
                let (target, trigger) = if left_target {
                    (id, other)
                } else {
                    (other, id)
                };
                cues.push(Cue{kind,ids:vec![target,trigger],first:&windows[start],last:&windows[end],band:Some(k),priority:if duration>=1.{3}else{2},
                    evidence:json!({"continuous_window_span_s":duration,"aligned_windows":end-start+1,"last_level_gap_db":round1(delta),
                    "last_shared_min_pct":round1(100.*windows[end].narrow[k].min(b[end].narrow[k])),"last_max_crest_db":round1(windows[end].crest().max(b[end].crest())),
                    "coactive_windows":shared,"coactive_spectral_similarity_pct":round1(100.*similarity/shared as f32)}),listen});
            }
        }
    }
    cues.sort_by_key(|c| (std::cmp::Reverse(c.priority), c.first.start));
    let total = cues.len();
    let results:Vec<_>=cues.into_iter().take(32).map(|c|{
        let a=c.first.start;let b=c.last.start+c.last.len;
        let (x,y)=(tick(a),tick(b));
        let (begin,bars)=review::audition_window(&meter,bounds.0,x,y);
        let band=c.band.map(|i|[EDGES[i],EDGES[i+1]]);
        let mut suggestion=match c.kind{
            "mono_loss"=>json!({"action":"check_polarity_and_width","width_pct":[75,95]}),
            "reverb_buildup"=>json!({"action":"lower_send","change_db":[-3,-1]}),
            _=>json!({"action":"dynamic_eq","frequency_hz":band.map(|[lo,hi]|(lo as f64*hi as f64).sqrt().round() as u32),"maximum_reduction_db":[1.,3.],"attack_ms":[1,10],"release_ms":[50,180]})
        };
        suggestion["target_track"]=json!(c.ids[0]);suggestion["trigger_track"]=json!(c.ids.get(1));
        json!({"type":c.kind,"tracks":c.ids,"start_seconds":seconds(a),"end_seconds":seconds(b),"range_ticks":[x,y],
            "positions":[meter.position(x).to_string(),meter.position(y).to_string()],"frequency_hz":band,"evidence":c.evidence,
            "severity":if c.priority==3{"moderate"}else{"listen"},"confidence":if c.priority==1{"low"}else{"medium"},
            "limitations":"Sampled isolated taps. Processing, intentional layering and the listener can change the interpretation. Roles may use track names.",
            "listen_for":c.listen,"suggestion":suggestion,"audition":{"action":"prepare","matched":true,"start":format!("{begin}t"),"bars":bars}})
    }).collect();
    contrast.sort_by(|a, b| b.0.total_cmp(&a.0));
    let pairs=contrast.iter().take(32).map(|&(similarity,a,b,count)|json!({
        "tracks":[a,b],"coactive_windows":count,"shared_band_distribution_pct":similarity,"spectral_contrast_pct":round1(100.-similarity)
    })).collect::<Vec<_>>();
    // Runs need adjoining windows. Say so when the range was too long for that.
    let adjoining = map
        .values()
        .all(|w| w.windows(2).all(|w| w[0].start + w[0].len >= w[1].start));
    json!({"sustained_overlaps_checked":comparisons > 0 && adjoining,"layer_similarity":pairs,"findings":results,"total":total,"pairs_checked":comparisons,"profiles":profiles,"edges_hz":EDGES,"fft_frames":FFT_SIZE,
    "scope":"Up to 16384 aligned windows per tap. Center occupancy estimates 800 Hz to 6 kHz. Sustained cues require overlapping time windows and co-activity. No masking verdict."})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_attacks_and_contrast_are_descriptive() {
        let mut p = Project::demo_4bar();
        let id = p.tracks[0].id;
        let other = p.add_track("Alternate").unwrap();
        let mut x = vec![0.; 48000];
        for at in [500, 12500, 24500, 36500] {
            for (i, s) in x[at..at + 200].iter_mut().enumerate() {
                *s = (i as f32 * 0.2).sin() * 0.8;
            }
        }
        let w = measure_spectrum(48000, &x, &x, Some(4096), true).1;
        let m = HashMap::from([(id, w.clone()), (other, w)]);
        let d = inspect(&p, (0, 3840), 48000, &m);
        assert_eq!(d["profiles"][0]["max_identical_peak_segments"], 4);
        assert_eq!(d["layer_similarity"][0]["spectral_contrast_pct"], 0.);
    }
    fn windows(f: f32, gate: impl Fn(usize) -> bool, invert: bool) -> Vec<SpectrumWindow> {
        let l: Vec<_> = (0..48000)
            .map(|i| {
                if gate(i) {
                    0.4 * (std::f32::consts::TAU * f * i as f32 / 48000.).sin()
                } else {
                    0.
                }
            })
            .collect();
        let r = l
            .iter()
            .map(|&v| if invert { -v } else { v })
            .collect::<Vec<_>>();
        measure_spectrum(48000, &l, &r, Some(4096), true).1
    }
    #[test]
    fn overlap_coverage_requires_a_pair_and_uses_exclusive_end_for_audition() {
        let mut p = Project::demo_4bar();
        p.transport.bpm = 120.;
        let first = p.tracks[0].id;
        let second = p.add_track("Second").unwrap();
        let mut map = HashMap::new();
        assert_eq!(
            inspect(&p, (0, 3840), 48000, &map)["sustained_overlaps_checked"],
            false
        );
        let tone: Vec<_> = (0..96000)
            .map(|i| 0.2 * (i as f32 * std::f32::consts::TAU * 290. / 48000.).sin())
            .collect();
        let w = measure_spectrum(48000, &tone, &tone, Some(4096), true).1;
        map.insert(first, w.clone());
        assert_eq!(
            inspect(&p, (0, 3840), 48000, &map)["sustained_overlaps_checked"],
            false
        );
        map.insert(second, w);
        let report = inspect(&p, (0, 3840), 48000, &map);
        assert_eq!(report["sustained_overlaps_checked"], true);
        let cue = &report["findings"][0];
        assert_eq!(cue["range_ticks"], json!([0, 3840]));
        assert_eq!(cue["audition"]["bars"], 1);
    }

    #[test]
    fn bright_attack_targets_highs_even_with_a_strong_low_fundamental() {
        let p = Project::demo_4bar();
        let mut data: Vec<_> = (0..4096)
            .map(|i| 0.0215 * (i as f32 * std::f32::consts::TAU * 290. / 48000.).sin())
            .collect();
        data[2048] += 0.8;
        let w = measure_spectrum(48000, &data, &data, Some(4096), true).1;
        assert_eq!(w[0].dominant(), 6);
        let map = HashMap::from([(p.tracks[0].id, w)]);
        let report = inspect(&p, (0, 3840), 48000, &map);
        let cue = &report["findings"][0];
        assert_eq!(cue["type"], "harsh_transient");
        assert!(cue["frequency_hz"][0].as_u64().unwrap() >= 2000);
    }

    #[test]
    fn shared_low_mid_evidence_does_not_depend_on_track_ids() {
        let mut p = Project::demo_4bar();
        let first = p.tracks[0].id;
        let second = p.add_track("Alternate").unwrap();
        let low = windows(290., |_| true, false);
        let mix: Vec<_> = (0..48000)
            .map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / 48000.;
                0.24 * (290. * phase).sin() + 0.30 * (880. * phase).sin()
            })
            .collect();
        let dual = measure_spectrum(48000, &mix, &mix, Some(4096), true).1;
        let result = |left, right| {
            let map = HashMap::from([(first, left), (second, right)]);
            inspect(&p, (0, 3840), 48000, &map)["findings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["type"] == "low_mid_congestion")
                .map(|f| (f["frequency_hz"].clone(), f["range_ticks"].clone()))
        };
        let forward = result(low.clone(), dual.clone());
        let backward = result(dual, low);
        assert_eq!(
            forward, backward,
            "exchanging track IDs changed the measured evidence"
        );
        assert_eq!(forward.unwrap().0, json!([250, 320]));
        assert!(
            result(
                windows(290., |_| true, false),
                windows(880., |_| true, false)
            )
            .is_none()
        );
    }

    #[test]
    fn controlled_cues() {
        let mut p = Project::demo_4bar();
        p.add_track("808").unwrap();
        p.tracks[0].name = "Kick".into();
        let detect = |a, b, kind: &str| {
            let map = HashMap::from([(p.tracks[0].id, a), (p.tracks[1].id, b)]);
            inspect(&p, (0, 3840), 48000, &map)["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["type"] == kind)
        };
        let tone = |f| windows(f, |_| true, false);
        let silence = || windows(220., |_| false, false);
        assert!(detect(tone(290.), tone(290.), "low_mid_congestion"));
        assert!(detect(tone(950.), tone(950.), "vocal_space"));
        assert!(!detect(
            windows(290., |i| i < 23000, false),
            windows(290., |i| i > 25000, false),
            "low_mid_congestion"
        ));
        assert!(!detect(
            tone(60.),
            windows(60., |i| i % 12000 < 2200, false),
            "kick_bass_interaction"
        ));
        assert!(detect(tone(60.), tone(60.), "kick_bass_interaction"));
        assert!(detect(
            windows(5500., |i| (1900..2050).contains(&i), false),
            silence(),
            "harsh_transient"
        ));
        assert!(detect(
            windows(310., |_| true, true),
            silence(),
            "mono_loss"
        ));
        assert!(!detect(
            windows(250., |i| i < 900, false),
            silence(),
            "low_mid_congestion"
        ));
        let distorted: Vec<f32> = (0..48000)
            .map(|i| {
                if i % 12000 < 2800 {
                    (12. * (i as f32 * 0.13).sin()).tanh() * 0.5
                } else {
                    0.
                }
            })
            .collect();
        assert!(!detect(
            measure_spectrum(48000, &distorted, &distorted, Some(4096), true).1,
            silence(),
            "harsh_transient"
        ));
        assert!(!detect(tone(5900.), silence(), "harsh_transient"));
    }

    #[test]
    fn long_songs_still_report_sustained_overlaps() {
        // Six minutes, just past what 4096 windows cover without a gap.
        let frames = 360 * 48_000;
        let tone: Vec<f32> = (0..4800)
            .map(|i| 0.4 * (std::f32::consts::TAU * 290. * i as f32 / 48_000.).sin())
            .collect();
        let tone: Vec<f32> = tone.iter().copied().cycle().take(frames).collect();
        let mut p = Project::demo_4bar();
        let first = p.tracks[0].id;
        let second = p.add_track("Pad").unwrap();
        let windows = measure_spectrum(48_000, &tone, &tone, Some(review_windows(frames)), true).1;
        let review = |windows: Vec<SpectrumWindow>| {
            let map = HashMap::from([(first, windows.clone()), (second, windows)]);
            let review = inspect(&p, (0, 360 * 1920), 48_000, &map);
            let found = review["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["type"] == "low_mid_congestion");
            (found, review["sustained_overlaps_checked"].clone())
        };
        assert_eq!(review(windows.clone()), (true, json!(true)));
        // Past the window limit the review says what it couldn't check.
        let sparse = windows.into_iter().step_by(3).collect();
        assert_eq!(review(sparse), (false, json!(false)));
    }
}
