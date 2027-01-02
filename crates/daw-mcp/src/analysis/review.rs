//! Evidence from freshly rendered, aligned stems. No model, audio upload or extra render.
//! 125ms blocks distinguish genuine co-activity from parts occupying different phrases.
use super::*;

const SECONDS: usize = 180;
const SLOTS: usize = 32; // four-second listening window
#[derive(Default, Clone, Copy)]
struct Power {
    full: f64,
    phone: f64,
    low: f64,
}
struct Filter {
    c: [f64; 5],
    s: [f64; 2],
}
impl Filter {
    fn new(rate: u32, hz: f64, high: bool) -> Self {
        // Second-order Butterworth high/low pass, -3 dB at the named cutoff.
        let w = std::f64::consts::TAU * hz.min(f64::from(rate) * 0.45) / f64::from(rate);
        let alpha = w.sin() / std::f64::consts::SQRT_2;
        let co = w.cos();
        let a0 = 1. + alpha;
        let b = if high { (1. + co) / 2. } else { (1. - co) / 2. };
        Self {
            c: [
                b / a0,
                if high { -2. * b / a0 } else { 2. * b / a0 },
                b / a0,
                -2. * co / a0,
                (1. - alpha) / a0,
            ],
            s: [0.; 2],
        }
    }
    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        let [b0, b1, b2, a1, a2] = self.c;
        let y = b0 * x + self.s[0];
        self.s = [b1 * x - a1 * y + self.s[1], b2 * x - a2 * y];
        y
    }
}
#[derive(Clone)]
pub(super) struct Stem {
    id: u64,
    blocks: Vec<Power>,
    rate: u32,
    block_len: usize,
    frames: usize,
}
impl Stem {
    /// Retain alignment and raw dry measurements; suppress whole listening
    /// cue blocks that cross or sit outside an open Master gain route.
    pub(super) fn restrict_to_routes(&mut self, spans: &[(u64, u64)]) {
        for (i, block) in self.blocks.iter_mut().enumerate() {
            let from = i * self.block_len;
            let len = self.block_len.min(self.frames.saturating_sub(from));
            if !window_inside_route(spans, from, len) {
                *block = Power::default();
            }
        }
    }

    pub(super) fn measure(id: u64, a: &DecodedAudio, frames: usize) -> Self {
        let rate = a.sample_rate;
        let block_len = (rate as usize / 8).max(1);
        let frames = frames.min(a.frame_count()).min(rate as usize * SECONDS);
        let (mut hp, mut lp, mut ll, mut rr) = (
            Filter::new(rate, 180., true),
            Filter::new(rate, 7000., false),
            Filter::new(rate, 180., false),
            Filter::new(rate, 180., false),
        );
        let mut blocks = Vec::with_capacity(frames.div_ceil(block_len));
        for (ls, rs) in a.left_slice()[..frames]
            .chunks(block_len)
            .zip(a.right_slice()[..frames].chunks(block_len))
        {
            let mut v = Power::default();
            for (&l, &r) in ls.iter().zip(rs) {
                let (l, r) = (f64::from(l), f64::from(r));
                if !l.is_finite() || !r.is_finite() {
                    continue;
                }
                let m = lp.step(hp.step((l + r) * 0.5));
                let (lo_l, lo_r) = (ll.step(l), rr.step(r));
                v.full += (l * l + r * r) * 0.5;
                v.phone += m * m;
                v.low += (lo_l * lo_l + lo_r * lo_r) * 0.5;
            }
            let n = ls.len() as f64;
            blocks.push(Power {
                full: v.full / n,
                phone: v.phone / n,
                low: v.low / n,
            });
        }
        Self {
            id,
            blocks,
            rate,
            block_len,
            frames,
        }
    }
}
fn db_ratio(a: f64, b: f64) -> f64 {
    10. * (a.max(1e-16) / b.max(1e-16)).log10()
}
fn rounded(db: f64) -> f64 {
    (db * 10.).round() / 10.
}
/// At most one actionable example per audio question. Analysis windows do not cross bounce bounds
/// and ignore the render tail. Never describe a monitoring approximation as physical listening.
pub(super) fn listen_cues(p: &Project, bounds: (u64, u64), stems: &[Stem]) -> Vec<Value> {
    let tempo = p.tempo_map();
    let (start, end) = bounds;
    let mut trans = None::<(f64, Value)>;
    let mut mask = None::<(f64, Value)>;
    for (i, left) in stems.iter().enumerate() {
        for right in stems.iter().skip(i + 1) {
            for (w, (a, b)) in left
                .blocks
                .chunks(SLOTS)
                .zip(right.blocks.chunks(SLOTS))
                .enumerate()
            {
                if a.len() != b.len() {
                    continue;
                }
                let from = w * SLOTS * left.block_len;
                let mut x = Power::default();
                let mut y = Power::default();
                let (mut both, mut shared) = (0, 0);
                let mut shared_energy = 0.;
                let mut both_span: Option<(usize, usize)> = None;
                let mut shared_span: Option<(usize, usize)> = None;
                for (slot, (v, z)) in a.iter().zip(b).enumerate() {
                    // -55 dBFS activity floor. Never compare the coloration of digital silence.
                    if v.full < 3.1623e-6 || z.full < 3.1623e-6 {
                        continue;
                    }
                    both += 1;
                    both_span = Some(match both_span {
                        Some((first, _)) => (first, slot),
                        None => (slot, slot),
                    });
                    x.full += v.full;
                    x.phone += v.phone;
                    y.full += z.full;
                    y.phone += z.phone;
                    if v.low / v.full > 0.35
                        && z.low / z.full > 0.35
                        && db_ratio(v.low, z.low).abs() <= 9.
                    {
                        shared += 1;
                        shared_energy += v.low.min(z.low);
                        shared_span = Some(match shared_span {
                            Some((first, _)) => (first, slot),
                            None => (slot, slot),
                        });
                    }
                }
                if both < 4 {
                    continue;
                }
                let span_bounds = |(first_slot, last_slot): (usize, usize)| {
                    let s_from = from + first_slot * left.block_len;
                    let s_to = (from + (last_slot + 1) * left.block_len)
                        .min(left.frames.min(right.frames));
                    let base = tempo.tick_to_sample(start, left.rate);
                    let ticks = [
                        tempo
                            .sample_to_tick(base + s_from as u64, left.rate)
                            .clamp(start, end),
                        tempo
                            .sample_to_tick(base + s_to as u64, left.rate)
                            .clamp(start, end),
                    ];
                    let ts = [
                        tempo.tick_to_seconds(start) + s_from as f64 / f64::from(left.rate),
                        (tempo.tick_to_seconds(start) + s_to as f64 / f64::from(left.rate))
                            .min(tempo.tick_to_seconds(end)),
                    ];
                    (ticks, ts)
                };
                let ratio = db_ratio(x.full, y.full);
                let filtered = db_ratio(x.phone, y.phone);
                let (ids, full, phone) = if filtered < ratio {
                    ([left.id, right.id], ratio, filtered)
                } else {
                    ([right.id, left.id], -ratio, -filtered)
                };
                // Prioritize pairs of prominent co-active stems over barely audible background details.
                let relevance = x.full.min(y.full) / a.len() as f64;
                if full.abs() <= 9.
                    && phone < -3.
                    && full - phone >= 6.
                    && trans.as_ref().is_none_or(|v| relevance > v.0)
                    && let Some(bs) = both_span
                {
                    let (ticks, ts) = span_bounds(bs);
                    if ticks[0] < ticks[1] {
                        trans = Some((
                            relevance,
                            json!({"code":"mono_translation","source":"rendered_stems","range_ticks":ticks,"song_seconds":ts,"track_ids":ids,
                        "evidence":{"first_minus_second_full_db":rounded(full),"first_minus_second_mono_180hz_7khz_db":rounded(phone),"coactive_blocks":both,"block_ms":125},
                        "listen_for":"Compare on full-range and a small speaker: does the first part lose its identity? Try articulation or upper harmonics before turning up the sub. This filter is a monitor approximation, not a device test."}),
                        ));
                    }
                }
                if shared >= 4
                    && mask.as_ref().is_none_or(|v| shared_energy > v.0)
                    && let Some(ss) = shared_span
                {
                    let (ticks, ts) = span_bounds(ss);
                    if ticks[0] < ticks[1] {
                        mask = Some((
                            shared_energy,
                            json!({"code":"possible_low_masking","source":"rendered_stems","range_ticks":ticks,"song_seconds":ts,"track_ids":[left.id,right.id],
                        "evidence":{"shared_low_blocks":shared,"coactive_blocks":both,"block_ms":125,"band":"below 180 Hz","max_level_difference_db":9},
                        "listen_for":"Both stems carry low energy at the same times. Can you follow both attacks together? Compare a short spacing or envelope edit against the original. Overlap alone does not prove masking."}),
                        ));
                    }
                }
            }
        }
    }
    [trans, mask]
        .into_iter()
        .flatten()
        .map(|(_, v)| v)
        .collect()
}

/// Cover a half-open finding without adding a bar for a release on a downbeat.
pub(super) fn audition_window(
    meter: &daw_core::SignatureMap,
    lower_bound: u64,
    a: u64,
    b: u64,
) -> (u64, u64) {
    let first_bar = meter.bar_index(a);
    let last_bar = meter.bar_index(b.saturating_sub(1).max(a));
    let begin = meter.bar_tick(first_bar).max(lower_bound);
    let mut bars = (last_bar.saturating_sub(first_bar) + 1).clamp(1, 8);
    if meter.shift_bars(begin, bars as i64) < b && bars < 8 {
        bars += 1;
    }
    (begin, bars)
}

// Keep all evidence for existing clients. Rank distinct listening questions
// separately, so a long list of similar MIDI cues cannot hide a mix concern.
fn highlights(cues: &[Value], args: &Map<String, Value>) -> Vec<Value> {
    let reference = args.get("groove_reference_track").and_then(Value::as_u64);
    let intent = args.get("intent").unwrap_or(&Value::Null);
    let mut order: Vec<_> = cues.iter().collect();
    order.sort_by_key(|cue| {
        let code = cue["code"].as_str().unwrap_or("");
        let anchored = reference.is_some_and(|id| {
            cue["track_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|v| *v == id))
        });
        let relevant = (intent["groove"].is_string()
            && matches!(code, "kick_bass_pocket" | "short_hat_choke"))
            || (intent["desired_density"].is_string()
                && matches!(
                    code,
                    "section_return" | "return_phrase" | "possible_low_masking"
                ))
            || (intent["vocal_style"].is_string() && code == "mono_translation");
        std::cmp::Reverse((anchored, relevant, cue["source"] == "rendered_stems"))
    });
    let mut seen = std::collections::BTreeSet::new();
    order
        .into_iter()
        .filter(|cue| seen.insert(cue["code"].as_str().unwrap_or("")))
        .take(3)
        .cloned()
        .collect()
}

pub(super) fn report(
    p: &Project,
    bounds: (u64, u64),
    stems: &[Stem],
    eligible: usize,
    partial: bool,
    args: &Map<String, Value>,
) -> Value {
    let mut details = Value::Null;
    let (mut cues, score_partial) = crate::tools::review_events(
        p,
        bounds.0,
        bounds.1,
        args.get("intent").unwrap_or(&Value::Null),
        args.get("groove_reference_track").and_then(Value::as_u64),
        &mut details,
    );
    let skipped = details
        .as_object_mut()
        .and_then(|d| d.remove("events_skipped"))
        .unwrap_or_default();
    cues.extend(listen_cues(p, bounds, stems));
    let meter = p.signature_map();
    for cue in &mut cues {
        let (Some(a), Some(b)) = (
            cue["range_ticks"][0].as_u64(),
            cue["range_ticks"][1].as_u64(),
        ) else {
            continue;
        };
        cue["bar"] = json!(meter.bar_index(a) + 1);
        cue["position"] = json!(meter.position(a).to_string());
        cue["confidence"] = if cue["source"] == "project_events" {
            json!({"observation":"counted score events; instrument roles may be inferred","musical_verdict":"unrated"})
        } else {
            json!({"observation":"measured from the listed rendered stems","musical_verdict":"unrated"})
        };
        // Keep a pre-computed arrangement cue audition (e.g. section_return).
        if cue.get("audition").is_some_and(|v| !v.is_null()) {
            continue;
        }
        // A repeated phrase is tested at its ending; other cues must cover [a, b].
        let (begin, bars) = if cue["code"] == "return_phrase" {
            let anchor = b.saturating_sub(1);
            let begin = meter
                .bar_tick(meter.bar_index(anchor).saturating_sub(1))
                .max(bounds.0);
            (begin, 2u64)
        } else {
            audition_window(&meter, bounds.0, a, b)
        };
        cue["audition"] =
            json!({"action":"prepare","start":format!("{begin}t"),"bars":bars,"matched":true});
    }
    let duration =
        p.tempo_map().tick_to_seconds(bounds.1) - p.tempo_map().tick_to_seconds(bounds.0);
    json!({"highlights":highlights(&cues,args),"musicianship":details,"range_ticks":[bounds.0,bounds.1],"cues":cues,"event_coverage_limited":score_partial,"events_skipped":skipped,
        "audio_coverage":{"limited":partial || duration>SECONDS as f64 || stems.len()<eligible,
            "unmeasured_count":eligible.saturating_sub(stems.len()),"eligible_source_tracks":eligible,"measured_stems":stems.len(),"seconds_limit":SECONDS,"truncated":duration>SECONDS as f64,"incomplete_mix":partial},
        "interpretation":"No audio was sent to a model. Event evidence describes the score; isolated dry-stem measurements are not the processed Master mix. The route filter limits cue windows when possible; downstream processing and bounded scans may require conservative evidence. Missing cues are not a pass.",
        "next":["Choose one cue or explicitly keep an intentional choice.","Stage one local edit with batch(dry_run:true); do not edit the source as a listening shortcut.","Only if access.can_compare, prepare audition_preview for the cue, then switch original/proposed at matched level. Reject or discard if the difference is not preferable.","After approved Apply, recheck the analysis_job or render the same range again if permitted. Undo is one step."]})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(id: u64, hz: f64, active: impl Fn(f64) -> bool, invert: bool) -> Stem {
        let rate = 16000;
        let l: Vec<_> = (0..rate * 4)
            .map(|i| {
                let sec = f64::from(i) / f64::from(rate);
                if active(sec) {
                    (0.2 * (std::f64::consts::TAU * hz * sec).sin()) as f32
                } else {
                    0.
                }
            })
            .collect();
        let r = l.iter().map(|s| if invert { -s } else { *s }).collect();
        Stem::measure(
            id,
            &DecodedAudio::from_channels(rate, l, r, vec![]),
            usize::MAX,
        )
    }
    #[test]
    fn rendered_review_honors_timing_stereo_and_loop_offset() {
        let p = Project::default();
        let start = 3840;
        let end = start + 7680;
        let c = listen_cues(
            &p,
            (start, end),
            &[
                tone(1, 49., |_| true, false),
                tone(2, 800., |_| true, false),
            ],
        );
        let t = c.iter().find(|v| v["code"] == "mono_translation").unwrap();
        assert_eq!(t["track_ids"], json!([1, 2]));
        assert!(
            t["evidence"]["first_minus_second_full_db"]
                .as_f64()
                .unwrap()
                .abs()
                < 0.1
        );
        assert!(
            t["evidence"]["first_minus_second_mono_180hz_7khz_db"]
                .as_f64()
                .unwrap()
                < -18.
        );
        assert_eq!(t["range_ticks"][0], start);
        assert!(t["range_ticks"][1].as_u64().unwrap() <= end);
        assert!(!c.iter().any(|v| v["code"] == "possible_low_masking"));
        let c = listen_cues(
            &p,
            (start, end),
            &[
                tone(1, 60., |s| s < 2., false),
                tone(2, 75., |s| s >= 2., false),
            ],
        );
        assert!(
            c.is_empty(),
            "Non-overlapping stems are not competing: {c:?}"
        );
        let c = listen_cues(
            &p,
            (start, end),
            &[tone(1, 60., |_| true, true), tone(2, 75., |_| true, false)],
        );
        assert!(
            c.iter().any(|v| v["code"] == "possible_low_masking"),
            "Antiphase bass still has full-range energy"
        );
    }
    #[test]
    fn highlights_follow_brief_and_keep_different_questions() {
        let cues = [
            "return_phrase",
            "section_return",
            "short_hat_choke",
            "short_hat_choke",
            "kick_bass_pocket",
        ]
        .map(|code| json!({"code":code,"track_ids":[2]}));
        let ranked = highlights(
            &cues,
            json!({"intent":{"groove":"loose"}}).as_object().unwrap(),
        );
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0]["code"], "short_hat_choke");
        assert_eq!(ranked[1]["code"], "kick_bass_pocket");
    }
    #[test]
    fn sampling_sections_is_not_the_same_as_skipping_notes() {
        let mut p = Project::demo_4bar();
        for bar in 0..3 {
            p.add_section(bar * 3840, "Part");
        }
        let v = report(&p, (0, 4 * 3840), &[], 1, false, &Map::new());
        assert_eq!(v["event_coverage_limited"], true);
        assert_eq!(v["events_skipped"], false);
        assert!(v["musicianship"].get("events_skipped").is_none());
    }
    #[test]
    fn review_without_stems_is_not_a_clean_bill_of_health() {
        let p = Project::default();
        let v = report(&p, (0, 2000), &[], 3, true, &Map::new());
        assert_eq!(v["audio_coverage"]["measured_stems"], 0);
        assert_eq!(v["audio_coverage"]["limited"], true);
        assert_eq!(v["audio_coverage"]["unmeasured_count"], 3);
        assert_eq!(v["audio_coverage"]["incomplete_mix"], true);
        assert!(
            !v["cues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["source"] == "rendered_stems")
        );
    }

    #[test]
    fn review_audition_covers_flagged_switchglass_interval() {
        let mut p = Project::default();
        p.transport.bpm = 113.0;
        let t1 = p.add_track("Drums").unwrap();
        let t2 = p.add_track("Bass").unwrap();
        let end = p.tempo_map().seconds_to_tick(13.0);
        let rate = 48_000u32;
        let frames = (13.0 * f64::from(rate)) as usize;
        let make = |id: u64, freq: f64, enter_secs: f64| {
            let enter = (enter_secs * f64::from(rate)) as usize;
            let sig: Vec<f32> = (0..frames)
                .map(|i| {
                    if i < enter {
                        0.0
                    } else {
                        (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin()
                            as f32
                            * 0.3
                    }
                })
                .collect();
            let audio = DecodedAudio::from_channels(rate, sig.clone(), sig, vec![]);
            Stem::measure(id, &audio, frames)
        };
        let stems = vec![make(t1, 60.0, 0.0), make(t2, 80.0, 8.761)];
        let rep = report(&p, (0, end), &stems, 2, false, &Map::new());
        let cue = rep["cues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == "possible_low_masking")
            .expect("expected low masking cue");
        let a = cue["range_ticks"][0].as_u64().unwrap();
        let b = cue["range_ticks"][1].as_u64().unwrap();
        let aud_start = cue["audition"]["start"]
            .as_str()
            .unwrap()
            .trim_end_matches('t')
            .parse::<u64>()
            .unwrap();
        let aud_bars = cue["audition"]["bars"].as_i64().unwrap();
        let aud_end = p.signature_map().shift_bars(aud_start, aud_bars);
        assert!(
            aud_start <= a,
            "audition starts after cue: {aud_start} > {a}"
        );
        assert!(aud_end >= b, "audition ends before cue: {aud_end} < {b}");
        let edit_tick = p.tempo_map().seconds_to_tick(9.431);
        assert!(
            (aud_start..aud_end).contains(&edit_tick),
            "edit at 9.431s ({edit_tick}) outside [{aud_start}, {aud_end})"
        );
    }
}
