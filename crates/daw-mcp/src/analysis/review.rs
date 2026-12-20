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
pub(super) struct Stem {
    id: u64,
    blocks: Vec<Power>,
    rate: u32,
    block_len: usize,
    frames: usize,
}
impl Stem {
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
                let to = (from + a.len() * left.block_len).min(left.frames.min(right.frames));
                let base = tempo.tick_to_sample(start, left.rate);
                let ticks = [
                    tempo
                        .sample_to_tick(base + from as u64, left.rate)
                        .clamp(start, end),
                    tempo
                        .sample_to_tick(base + to as u64, left.rate)
                        .clamp(start, end),
                ];
                if ticks[0] >= ticks[1] {
                    continue;
                }
                let ts = [
                    tempo.tick_to_seconds(start) + from as f64 / f64::from(left.rate),
                    (tempo.tick_to_seconds(start) + to as f64 / f64::from(left.rate))
                        .min(tempo.tick_to_seconds(end)),
                ];
                let mut x = Power::default();
                let mut y = Power::default();
                let (mut both, mut shared) = (0, 0);
                let mut shared_energy = 0.;
                for (v, z) in a.iter().zip(b) {
                    // -55 dBFS activity floor. Never compare the coloration of digital silence.
                    if v.full < 3.1623e-6 || z.full < 3.1623e-6 {
                        continue;
                    }
                    both += 1;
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
                    }
                }
                if both < 4 {
                    continue;
                }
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
                {
                    trans = Some((
                        relevance,
                        json!({"code":"mono_translation","source":"rendered_stems","range_ticks":ticks,"song_seconds":ts,"track_ids":ids,
                    "evidence":{"first_minus_second_full_db":rounded(full),"first_minus_second_mono_180hz_7khz_db":rounded(phone),"coactive_blocks":both,"block_ms":125},
                    "listen_for":"Compare on full-range and a small speaker: does the first part lose its identity? Try articulation or upper harmonics before turning up the sub. This filter is a monitor approximation, not a device test."}),
                    ));
                }
                if shared >= 4 && mask.as_ref().is_none_or(|v| shared_energy > v.0) {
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
    [trans, mask]
        .into_iter()
        .flatten()
        .map(|(_, v)| v)
        .collect()
}
pub(super) fn report(
    p: &Project,
    bounds: (u64, u64),
    stems: &[Stem],
    eligible: usize,
    partial: bool,
) -> Value {
    let (mut cues, score_partial) = crate::tools::score_cues(p, bounds.0, bounds.1);
    cues.extend(listen_cues(p, bounds, stems));
    let meter = p.signature_map();
    for cue in &mut cues {
        let (Some(a), Some(b)) = (
            cue["range_ticks"][0].as_u64(),
            cue["range_ticks"][1].as_u64(),
        ) else {
            continue;
        };
        // Put the accent in context (don't start a player the instant the accent ends).
        // A repeated phrase is tested at its ending; comparing a 12-bar identical opening hides the relevant choice.
        let anchor = if cue["code"] == "return_phrase" {
            b.saturating_sub(1)
        } else {
            a
        };
        let begin = meter
            .bar_tick(meter.bar_index(anchor).saturating_sub(1))
            .max(bounds.0);
        cue["confidence"] = if cue["source"] == "project_events" {
            json!({"observation":"counted score events; instrument roles may be inferred","musical_verdict":"unrated"})
        } else {
            json!({"observation":"measured from the listed rendered stems","musical_verdict":"unrated"})
        };
        cue["audition"] =
            json!({"action":"prepare","start":format!("{begin}t"),"bars":2,"matched":true});
    }
    let duration =
        p.tempo_map().tick_to_seconds(bounds.1) - p.tempo_map().tick_to_seconds(bounds.0);
    json!({"range_ticks":[bounds.0,bounds.1],"cues":cues,"event_coverage_limited":score_partial,
        "audio_coverage":{"eligible_source_tracks":eligible,"measured_stems":stems.len(),"seconds_limit":SECONDS,"truncated":duration>SECONDS as f64,"incomplete_mix":partial},
        "interpretation":"No audio was sent to a model. Event evidence describes the score; stem measurements describe this render, not subjective quality. Missing cues are not a pass.",
        "next":["Choose one cue or explicitly keep an intentional choice.","Stage one local edit with batch(dry_run:true); do not edit the source as a listening shortcut.","Prepare audition_preview for the cue, then switch original/proposed at matched level. Reject or discard if the difference is not preferable.","After approval apply_preview, bounce the same range again, and compare. Undo is one step."]})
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
    fn review_without_stems_is_not_a_clean_bill_of_health() {
        let p = Project::default();
        let v = report(&p, (0, 2000), &[], 3, true);
        assert_eq!(v["audio_coverage"]["measured_stems"], 0);
        assert_eq!(v["audio_coverage"]["incomplete_mix"], true);
        assert!(
            !v["cues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["source"] == "rendered_stems")
        );
    }
}
