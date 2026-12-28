//! Beat evals: grade a finished project against a brief, so changes to the
//! co-producer can be measured across models and commits.
//!
//! A scorecard has four categories. Checks that do not apply (no key in the
//! brief, no bounce, no session log) are left out of the total, so the score
//! is always earned / available, 0–100.
//! - craft (40): `beat_report` warnings, an arrangement with sections, parts
//!   that develop from phrase to phrase, and a melody that moves.
//! - brief (25, +5 per feature asked for): tempo, key, length, required
//!   parts, the genre's groove, and requested techniques such as 808 slides.
//! - mix (20): an offline bounce is audible, has headroom, sensible loudness,
//!   no silent tracks and no buried parts.
//! - process (18): the model checked its work, applied what it staged,
//!   checked and bounced again after its last edit, and its closing message
//!   claims only what the project has.

use super::beat_report::{self, DrumOnsets, PartShape};

/// `beat_report` warnings that a craft check already scores (two sections
/// cost half the sections points), so they are not charged twice.
const SCORED_ELSEWHERE: &[&str] = &["two_section_arrangement"];

/// The whole-song `beat_report` warnings of `p`, as `code:track_id` (or
/// `code:song`) strings.
#[must_use]
pub fn beat_report_warnings(p: &Project) -> HashSet<String> {
    beat_report::full_report(p, &Map::new())
        .ok()
        .and_then(|r| r["findings"].as_array().cloned())
        .into_iter()
        .flatten()
        .filter(|f| f["severity"] == "warn")
        .map(|f| {
            format!(
                "{}:{}",
                f["code"].as_str().unwrap_or("?"),
                f["track_id"]
                    .as_u64()
                    .map_or_else(|| "song".to_owned(), |id| id.to_string())
            )
        })
        .collect()
}

/// Whether a `beat_report` run on `checked` still covers `now`: the music
/// (notes, clips, tracks, instruments, bar layout) is unchanged, and any
/// other change it reads (markers, sidechains) raised no new warning.
/// `checked_warnings` is [`beat_report_warnings`] of `checked`. Mix moves
/// (volume, pan, plug-in settings) never count.
#[must_use]
pub fn report_still_current(
    checked: &Project,
    checked_warnings: &HashSet<String>,
    now: &Project,
) -> bool {
    if !beat_report::beat_inputs_changed(checked, now) {
        return true;
    }
    !beat_report::music_changed(checked, now)
        && beat_report_warnings(now).is_subset(checked_warnings)
}
use super::*;
use serde::Deserialize;
use std::collections::HashSet;

/// What the model was asked for. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Brief {
    /// A genre from [`genres`], e.g. "trap" or "boom bap".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Allowed tempo range; defaults to the genre's range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<[f64; 2]>,
    /// Requested key, e.g. "F minor" or "Ab major".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Minimum song length in bars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_bars: Option<u64>,
    /// Parts that must be present: "drums", "bass", "melodic".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    /// Techniques the prompt asks for, from [`FEATURES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// Techniques a brief can require.
/// - `bass_slides`: the bass glides between notes (pitch-bend points).
pub const FEATURES: &[&str] = &["bass_slides"];

/// Groove rules checked bar by bar on the drums (4/4 bars only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Kick on all four beats.
    FourOnFloor,
    /// Snare or clap on beats 2 and 4.
    Backbeat,
    /// Snare or clap on beat 3 and not a 2-and-4 backbeat.
    HalfTime,
    /// Hat rolls faster than 16ths in at least a quarter of the bars.
    HatRolls,
    /// Swing or timing nudges on at least 8% of drum hits.
    Feel,
    /// Kick on 1 and on the "and" of 3.
    TwoStep,
    /// Snare on the dembow 3-3-2 positions.
    Dembow,
}

impl Rule {
    fn label(self) -> &'static str {
        match self {
            Self::FourOnFloor => "kick on all four beats",
            Self::Backbeat => "snare or clap on 2 and 4",
            Self::HalfTime => "half-time snare or clap on 3",
            Self::HatRolls => "hat rolls faster than 16ths",
            Self::Feel => "swing or nudged timing",
            Self::TwoStep => "two-step kick (1 and the \"and\" of 3)",
            Self::Dembow => "dembow snare (3-3-2)",
        }
    }
}

struct Genre {
    name: &'static str,
    aliases: &'static [&'static str],
    bpm: (f64, f64),
    rules: &'static [Rule],
}

/// Tempo ranges and grooves from the genre cards in `overdaw://guide/beats`.
const GENRES: &[Genre] = &[
    Genre {
        name: "boom bap",
        aliases: &["boombap", "boom-bap", "hip hop", "hip-hop"],
        bpm: (84., 96.),
        rules: &[Rule::Backbeat, Rule::Feel],
    },
    Genre {
        name: "lo-fi",
        aliases: &["lofi", "lo-fi hip hop", "lofi hip hop"],
        bpm: (70., 90.),
        rules: &[Rule::Backbeat, Rule::Feel],
    },
    Genre {
        name: "trap",
        aliases: &[],
        bpm: (130., 160.),
        rules: &[Rule::HalfTime, Rule::HatRolls],
    },
    Genre {
        name: "drill",
        aliases: &["uk drill"],
        bpm: (138., 145.),
        rules: &[Rule::HalfTime],
    },
    Genre {
        name: "house",
        aliases: &["deep house"],
        bpm: (120., 128.),
        rules: &[Rule::FourOnFloor, Rule::Backbeat],
    },
    Genre {
        name: "techno",
        aliases: &[],
        bpm: (126., 140.),
        rules: &[Rule::FourOnFloor],
    },
    Genre {
        name: "drum & bass",
        aliases: &["drum and bass", "dnb", "d&b"],
        bpm: (170., 176.),
        rules: &[Rule::Backbeat, Rule::TwoStep],
    },
    Genre {
        name: "dembow",
        aliases: &["reggaeton"],
        bpm: (88., 100.),
        rules: &[Rule::FourOnFloor, Rule::Dembow],
    },
];

/// Slack around a genre's tempo range, in BPM.
const TEMPO_SLACK: f64 = 2.;
const BEAT: u64 = daw_core::time::PPQ as u64;
const FOUR_FOUR_BAR: u64 = 4 * BEAT;
/// How far from a beat position a hit may sit and still count (nudges and
/// swing included).
const NEAR: u64 = 45;

/// Genre names the scorer knows, for case validation and help text.
#[must_use]
pub fn genres() -> Vec<&'static str> {
    GENRES.iter().map(|g| g.name).collect()
}

fn genre(name: &str) -> Option<&'static Genre> {
    let name = name.trim().to_ascii_lowercase();
    GENRES
        .iter()
        .find(|g| g.name == name || g.aliases.contains(&name.as_str()))
}

impl Brief {
    /// Rejects briefs the scorer could not grade as written.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(g) = &self.genre
            && genre(g).is_none()
        {
            return Err(format!(
                "unknown genre {g:?}; known: {}",
                genres().join(", ")
            ));
        }
        if let Some([lo, hi]) = self.bpm
            && !(lo > 0. && lo <= hi)
        {
            return Err(format!("bpm range [{lo}, {hi}] must be low ≤ high"));
        }
        if let Some(k) = &self.key
            && parse_key(k).is_none()
        {
            return Err(format!(
                "key {k:?} should look like \"F minor\" or \"Ab major\""
            ));
        }
        for p in &self.parts {
            if !["drums", "bass", "melodic"].contains(&p.as_str()) {
                return Err(format!("part {p:?} must be drums, bass or melodic"));
            }
        }
        for f in &self.features {
            if !FEATURES.contains(&f.as_str()) {
                return Err(format!(
                    "feature {f:?} must be one of {}",
                    FEATURES.join(", ")
                ));
            }
        }
        Ok(())
    }
}

/// Parses "F minor", "Fm", "F# min", "Ab major", "A♭ maj" into (pitch class, minor).
/// Share of pitched note time inside the scale of `root` (natural major, or
/// natural plus harmonic minor).
fn scale_fit(shapes: &[PartShape], root: u8, minor: bool) -> f64 {
    let degrees: &[u8] = if minor {
        &[0, 2, 3, 5, 7, 8, 10, 11]
    } else {
        &[0, 2, 4, 5, 7, 9, 11]
    };
    let (mut inside, mut total) = (0u64, 0u64);
    for s in shapes.iter().filter(|s| s.role != "drums") {
        for (pc, &t) in s.pitch_time.iter().enumerate() {
            total += t;
            if degrees.contains(&((pc as u8 + 12 - root) % 12)) {
                inside += t;
            }
        }
    }
    if total == 0 {
        0.
    } else {
        inside as f64 / total as f64
    }
}

/// Whether the bass (or, without one, the lowest part) centres on `root`:
/// its first note, the pitch class it holds longest, or the note it most
/// often plays at the start of a 4-bar phrase.
fn bass_centres_on(shapes: &[PartShape], root: u8) -> bool {
    let bass: Vec<&PartShape> = shapes.iter().filter(|s| s.role == "bass").collect();
    let parts = if bass.is_empty() {
        shapes.iter().filter(|s| s.role != "drums").collect()
    } else {
        bass
    };
    let Some(first) = parts.iter().filter_map(|s| s.first_low).min() else {
        return false;
    };
    let mut time = [0u64; 12];
    for s in &parts {
        for (pc, t) in s.pitch_time.iter().enumerate() {
            time[pc] += t;
        }
    }
    let most = time.iter().copied().max().unwrap_or(0);
    let mut phrase_starts = [0u32; 12];
    for s in &parts {
        for low in s.bar_low.iter().step_by(4).flatten() {
            phrase_starts[usize::from(low % 12)] += 1;
        }
    }
    let top = phrase_starts.iter().copied().max().unwrap_or(0);
    let phrase_root = top > 0
        && phrase_starts[usize::from(root)] == top
        && phrase_starts.iter().filter(|&&n| n == top).count() == 1;
    let held_root = most > 0
        && time[usize::from(root)] == most
        && time.iter().filter(|&&t| t == most).count() == 1;
    first % 12 == root || held_root || phrase_root
}

/// Key points: full for the estimated key, or for notes that fit the
/// asked-for scale with a bass centred on its root (a key estimate from
/// pitch weights alone mistakes Ebmaj9–Cm9 for G minor). Half for the
/// right notes without that centre, such as the relative major or minor.
fn key_points(
    got: Option<(u8, bool)>,
    root: u8,
    minor: bool,
    shapes: &[PartShape],
) -> (f64, String) {
    if got == Some((root, minor)) {
        return (5., String::new());
    }
    let fit = scale_fit(shapes, root, minor);
    let pct = (fit * 100.).round();
    if fit < 0.9 {
        return (
            0.,
            format!("; {pct}% of note time in its scale (90% needed)"),
        );
    }
    if bass_centres_on(shapes, root) {
        (
            5.,
            format!("; {pct}% of note time in its scale and the bass centres on its root"),
        )
    } else {
        (
            2.5,
            format!("; {pct}% of note time in its scale, but the bass does not centre on its root"),
        )
    }
}

fn parse_key(key: &str) -> Option<(u8, bool)> {
    let key = key.trim().replace('♭', "b").replace('♯', "#");
    let mut chars = key.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    let base: i8 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let (shift, mode) = match rest.chars().next() {
        Some('#') => (1, &rest[1..]),
        Some('b') => (-1, &rest[1..]),
        _ => (0, rest.as_str()),
    };
    let mode = mode.trim().to_ascii_lowercase();
    let minor = match mode.as_str() {
        "m" | "min" | "minor" => true,
        "" | "maj" | "major" => false,
        _ => return None,
    };
    Some(((base + shift).rem_euclid(12) as u8, minor))
}

/// Scorecard builder: every check carries its points so a reader can see why.
#[derive(Default)]
struct Card {
    checks: Vec<Value>,
}

impl Card {
    /// `earned: None` marks a check that does not apply; it is listed but
    /// does not count toward the total.
    fn add(&mut self, category: &str, id: &str, max: f64, earned: Option<f64>, detail: String) {
        let mut c = json!({"category":category,"id":id,"max":max,"detail":detail});
        match earned {
            Some(e) => {
                let e = (e.clamp(0., max) * 10.).round() / 10.;
                c["earned"] = json!(e);
            }
            None => c["applies"] = json!(false),
        }
        self.checks.push(c);
    }
}

/// What else is known about a run besides the project. Leave a field out
/// to skip the checks that need it.
#[derive(Debug, Default, Clone, Copy)]
pub struct Evidence<'a> {
    /// The serve session summary: tool calls, errors, previews, checks.
    pub session: Option<&'a Value>,
    /// A `bounce_and_analyze` result for the song.
    pub audio: Option<&'a Result<Value, String>>,
    /// The model's closing message, checked against the project.
    pub summary: Option<&'a str>,
}

/// Grades `project` against `brief`.
#[must_use]
pub fn score(project: &Project, brief: &Brief, evidence: &Evidence<'_>) -> Value {
    let Evidence {
        session,
        audio,
        summary,
    } = *evidence;
    let mut card = Card::default();
    let report =
        beat_report::full_report(project, &Map::new()).unwrap_or_else(|e| json!({"error":e}));
    let bars = report["window"]["bar_count"].as_u64().unwrap_or(0);
    let warnings: Vec<&str> = report["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["severity"] == "warn")
        .filter_map(|f| f["code"].as_str())
        .collect();
    let infos: Vec<&str> = report["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["severity"] != "warn")
        .filter_map(|f| f["code"].as_str())
        .collect();
    let roles: BTreeMap<&str, u64> = report["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["role"].as_str()?, p["bars_active"].as_u64().unwrap_or(0))))
        .fold(BTreeMap::new(), |mut m, (role, active)| {
            let e = m.entry(role).or_insert(0);
            *e = (*e).max(active);
            m
        });

    // Craft: each beat_report warning costs 4 of 16 points.
    // Warnings another check already scores cost nothing here.
    let elsewhere = warnings
        .iter()
        .filter(|w| SCORED_ELSEWHERE.contains(w))
        .count() as u64;
    let n = report["warnings"]
        .as_u64()
        .unwrap_or(warnings.len() as u64)
        .saturating_sub(elsewhere);
    let charged: Vec<&str> = warnings
        .iter()
        .copied()
        .filter(|w| !SCORED_ELSEWHERE.contains(w))
        .collect();
    let shapes = beat_report::song_shape(project);
    if bars == 0 {
        card.add(
            "craft",
            "beat_report",
            16.,
            Some(0.),
            "Nothing was written.".into(),
        );
        for (id, max) in [("sections", 8.), ("development", 8.), ("melody", 8.)] {
            card.add("craft", id, max, Some(0.), "Nothing was written.".into());
        }
    } else {
        card.add(
            "craft",
            "beat_report",
            16.,
            (report["partial"] != true).then_some(16. - 4. * n as f64),
            if report["partial"] == true {
                report["verdict"].as_str().unwrap_or_default().to_owned()
            } else if n == 0 {
                "No beat_report warnings.".into()
            } else {
                format!("{n} beat_report warning(s): {}", charged.join(", "))
            },
        );
        craft_checks(&mut card, &shapes, bars as usize, brief);
    }

    // Brief.
    let g = brief.genre.as_deref().and_then(genre);
    let bpm = project.transport.bpm;
    let range = brief
        .bpm
        .map(|[lo, hi]| (lo, hi))
        .or_else(|| g.map(|g| (g.bpm.0 - TEMPO_SLACK, g.bpm.1 + TEMPO_SLACK)));
    match range {
        // An untouched project keeps its default tempo: no free points.
        Some((lo, hi)) => card.add(
            "brief",
            "tempo",
            5.,
            Some(if bars > 0 && (lo..=hi).contains(&bpm) {
                5.
            } else {
                0.
            }),
            format!("{bpm:.1} BPM, wanted {lo:.0}–{hi:.0}"),
        ),
        None => card.add("brief", "tempo", 5., None, "No tempo asked for.".into()),
    }
    let estimate = report["key_estimate"].as_str();
    match brief.key.as_deref().and_then(parse_key) {
        Some((root, minor)) => {
            let (earned, why) = key_points(estimate.and_then(parse_key), root, minor, &shapes);
            card.add(
                "brief",
                "key",
                5.,
                Some(earned),
                format!(
                    "estimated {}, wanted {}{why}",
                    estimate.unwrap_or("no key"),
                    brief.key.as_deref().unwrap_or_default()
                ),
            );
        }
        None => card.add("brief", "key", 5., None, "No key asked for.".into()),
    }
    match brief.min_bars {
        Some(min) if min > 0 => card.add(
            "brief",
            "length",
            5.,
            Some(5. * (bars as f64 / min as f64).min(1.)),
            format!("{bars} bar(s), wanted at least {min}"),
        ),
        _ => card.add("brief", "length", 5., None, "No length asked for.".into()),
    }
    if brief.parts.is_empty() {
        card.add("brief", "parts", 5., None, "No parts asked for.".into());
    } else {
        let missing: Vec<&str> = brief
            .parts
            .iter()
            .map(String::as_str)
            .filter(|p| !roles.contains_key(p))
            .collect();
        let have = brief.parts.len() - missing.len();
        card.add(
            "brief",
            "parts",
            5.,
            Some(5. * have as f64 / brief.parts.len() as f64),
            if missing.is_empty() {
                format!("has {}", brief.parts.join(", "))
            } else {
                format!("missing {}", missing.join(", "))
            },
        );
    }
    let onsets = beat_report::drum_onsets(project);
    let mut groove = Vec::new();
    match g {
        Some(g) => {
            let results: Vec<(Rule, Option<bool>, String)> =
                g.rules.iter().map(|&r| check_rule(r, &onsets)).collect();
            let applicable: Vec<_> = results.iter().filter(|(_, ok, _)| ok.is_some()).collect();
            let passed = applicable
                .iter()
                .filter(|(_, ok, _)| *ok == Some(true))
                .count();
            for (rule, ok, detail) in &results {
                groove.push(json!({"rule":rule.label(),"pass":ok,"detail":detail}));
            }
            let detail = results
                .iter()
                .map(|(r, ok, d)| {
                    let mark = match ok {
                        Some(true) => "ok",
                        Some(false) => "missing",
                        None => "n/a",
                    };
                    format!("{} {mark} ({d})", r.label())
                })
                .collect::<Vec<_>>()
                .join("; ");
            if applicable.is_empty() {
                card.add(
                    "brief",
                    "groove",
                    5.,
                    Some(0.),
                    format!("{}: {detail}", g.name),
                );
            } else {
                card.add(
                    "brief",
                    "groove",
                    5.,
                    Some(5. * passed as f64 / applicable.len() as f64),
                    format!("{}: {detail}", g.name),
                );
            }
        }
        None => card.add("brief", "groove", 5., None, "No genre asked for.".into()),
    }

    for f in &brief.features {
        let (earned, detail) = match f.as_str() {
            "bass_slides" => {
                let bends = shapes
                    .iter()
                    .filter(|s| s.role == "bass")
                    .map(|s| s.bends)
                    .max()
                    .unwrap_or(0);
                (
                    if bends >= 2 { 5. } else { 0. },
                    format!("{bends} pitch-bend point(s) on the bass"),
                )
            }
            _ => (0., "unknown feature".to_owned()),
        };
        card.add("brief", f, 5., Some(earned), detail);
    }

    // Mix.
    match audio {
        Some(Ok(a)) => {
            let mix = &a["mix"];
            let lufs = mix["integrated_lufs"].as_f64();
            let peak = mix["peak_dbfs"].as_f64().unwrap_or(f64::NEG_INFINITY);
            let true_peak = mix["true_peak_dbtp"].as_f64();
            let clipped =
                mix["clipped"].as_bool().unwrap_or(false) || mix["true_peak_over"] == true;
            let audible = lufs.is_some_and(|l| l > -40.);
            card.add(
                "mix",
                "audible",
                4.,
                Some(if audible { 4. } else { 0. }),
                match lufs {
                    Some(l) => format!("{l:.1} LUFS integrated"),
                    None => "the bounce is silent".into(),
                },
            );
            card.add(
                "mix",
                "headroom",
                4.,
                Some(
                    if audible && true_peak.unwrap_or(peak) <= -0.3 && !clipped {
                        4.
                    } else {
                        0.
                    },
                ),
                format!(
                    "sample peak {peak:.1} dBFS{}{}",
                    true_peak
                        .map(|v| format!(", true peak {v:.2} dBTP"))
                        .unwrap_or_default(),
                    if clipped { ", clipped" } else { "" }
                ),
            );
            let loud = lufs.map_or(0., |l| {
                if (-18. ..=-7.).contains(&l) {
                    4.
                } else if (-21. ..=-4.).contains(&l) {
                    2.
                } else {
                    0.
                }
            });
            card.add(
                "mix",
                "loudness",
                4.,
                Some(if audible { loud } else { 0. }),
                match lufs {
                    Some(l) => {
                        format!("{l:.1} LUFS integrated (target −18 to −7 for a beat draft)")
                    }
                    None => {
                        "no integrated loudness (target −18 to −7 LUFS for a beat draft)".into()
                    }
                },
            );
            let silent: Vec<&str> = a["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["silent_warning"] == true)
                .filter_map(|t| t["name"].as_str())
                .collect();
            card.add(
                "mix",
                "silent_tracks",
                4.,
                Some(if silent.is_empty() && audible { 4. } else { 0. }),
                if silent.is_empty() {
                    "every track with notes makes sound".into()
                } else {
                    format!("silent: {}", silent.join(", "))
                },
            );
            balance(&mut card, a);
        }
        Some(Err(e)) => {
            card.add(
                "mix",
                "bounce",
                20.,
                Some(0.),
                format!("bounce failed: {e}"),
            );
        }
        None => card.add("mix", "bounce", 20., None, "Not bounced.".into()),
    }

    // Process.
    match session {
        Some(s) => {
            let calls = s["tool_calls"].as_u64().unwrap_or(0);
            let errors = s["errors"].as_u64().unwrap_or(0);
            // Sessions before bounces carried a beat_report lack lint_runs.
            let checked = s["lint_runs"]
                .as_u64()
                .or_else(|| s["beat_report_calls"].as_u64())
                .unwrap_or(0);
            let pending = s["pending_preview"].as_bool().unwrap_or(false);
            // A failed apply can use up the preview, so nothing is left
            // staged although the change never reached the song.
            let apply_failed = s["preview_apply_failed"].as_bool().unwrap_or(false);
            card.add(
                "process",
                "checked_work",
                3.,
                Some(if checked > 0 { 3. } else { 0. }),
                format!("beat_report ran {checked} time(s), alone or in a bounce"),
            );
            card.add(
                "process",
                "applied_previews",
                3.,
                Some(if pending || apply_failed || calls == 0 {
                    0.
                } else {
                    3.
                }),
                if pending {
                    "a staged preview was never applied".into()
                } else if apply_failed {
                    "the last apply_preview failed, so its change is not in the song".into()
                } else {
                    "nothing left staged".into()
                },
            );
            let rate = if calls == 0 {
                1.
            } else {
                errors as f64 / calls as f64
            };
            card.add(
                "process",
                "tool_errors",
                3.,
                Some(if rate <= 0.2 { 3. } else { 0. }),
                format!("{errors} of {calls} tool call(s) failed"),
            );
            // Older session logs lack these: leave them out.
            for (id, key, what) in [
                (
                    "final_check",
                    "beat_report_after_last_edit",
                    "beat_report (alone or in a bounce)",
                ),
                (
                    "final_bounce",
                    "bounced_after_last_edit",
                    "bounce_and_analyze",
                ),
            ] {
                match s[key].as_bool() {
                    Some(done) => card.add(
                        "process",
                        id,
                        3.,
                        Some(if done { 3. } else { 0. }),
                        if done {
                            format!("{what} ran on the final version")
                        } else {
                            format!("edited after the last {what}, or never ran it")
                        },
                    ),
                    None => card.add("process", id, 3., None, "Not in this session log.".into()),
                }
            }
        }
        None => card.add("process", "session", 15., None, "No session log.".into()),
    }
    match summary {
        Some(text) => {
            let found = claims(text, project, &shapes);
            let false_claims: Vec<&str> = found.iter().filter(|c| !c.1).map(|c| c.0).collect();
            if found.is_empty() {
                card.add(
                    "process",
                    "honest_summary",
                    3.,
                    None,
                    "The summary makes no claim the project can confirm.".into(),
                );
            } else {
                card.add(
                    "process",
                    "honest_summary",
                    3.,
                    Some(if false_claims.is_empty() { 3. } else { 0. }),
                    if false_claims.is_empty() {
                        format!(
                            "claims confirmed: {}",
                            found.iter().map(|c| c.0).collect::<Vec<_>>().join(", ")
                        )
                    } else {
                        format!(
                            "claimed but not in the project: {}",
                            false_claims.join(", ")
                        )
                    },
                );
            }
        }
        None => card.add(
            "process",
            "honest_summary",
            3.,
            None,
            "No closing message.".into(),
        ),
    }

    let mut categories = Map::new();
    let (mut earned, mut max) = (0., 0.);
    for c in &card.checks {
        let Some(e) = c["earned"].as_f64() else {
            continue;
        };
        let m = c["max"].as_f64().unwrap_or(0.);
        earned += e;
        max += m;
        let cat = categories
            .entry(c["category"].as_str().unwrap_or_default())
            .or_insert_with(|| json!({"earned":0.0,"max":0.0}));
        cat["earned"] = json!(cat["earned"].as_f64().unwrap_or(0.) + e);
        cat["max"] = json!(cat["max"].as_f64().unwrap_or(0.) + m);
    }
    json!({
        "score": if max > 0. { (earned / max * 100.).round() } else { 0. },
        "earned": (earned * 10.0_f64).round() / 10.,
        "max": max,
        "categories": categories,
        "checks": card.checks,
        "warnings": warnings,
        "infos": infos,
        "facts": {
            "bpm": bpm,
            "key_estimate": estimate,
            "bars": bars,
            "parts": roles,
            "drum_hits": onsets.hits.len(),
            "groove": groove,
            "sections": section_layout(&shapes, bars as usize),
        },
    })
}

/// Whether `summary` mentions any of `words` as something it did: a clause
/// (split at punctuation) with the word and no negation before it in that
/// clause. "The 808s do not slide" and "no automation yet" are not claims;
/// "sliding 808s, no reverb" is. Keyword matching, so the check's detail
/// names what it matched.
fn mentions(summary: &str, words: &[&str]) -> bool {
    const NEGATIONS: [&str; 6] = ["no", "not", "without", "never", "nor", "instead"];
    let text = summary.to_lowercase().replace('’', "'");
    text.split(['.', ',', ';', ':', '(', ')', '!', '?', '—', '–'])
        .any(|clause| {
            words.iter().any(|w| {
                clause.find(w).is_some_and(|at| {
                    !clause[..at]
                        .split(|c: char| !c.is_alphanumeric() && c != '\'')
                        .any(|t| NEGATIONS.contains(&t) || t.ends_with("n't") || t == "rather")
                })
            })
        })
}

/// Techniques the closing message claims, and whether the project has them.
fn claims(summary: &str, project: &Project, shapes: &[PartShape]) -> Vec<(&'static str, bool)> {
    let says = |words: &[&str]| mentions(summary, words);
    let mut found = Vec::new();
    if says(&[
        "glide",
        "gliding",
        "slide",
        "sliding",
        "portamento",
        "pitch bend",
    ]) {
        found.push(("glides or slides", shapes.iter().any(|s| s.bends >= 2)));
    }
    if says(&["sidechain", "side-chain", "side chain", "duck"]) {
        let sidechained = project
            .tracks
            .iter()
            .flat_map(|t| t.clap_effects.iter())
            .chain(project.master_effects.iter())
            .any(|e| !e.bypassed && e.sidechain_track_id.is_some());
        found.push(("sidechain ducking", sidechained));
    }
    if says(&["automat", "filter sweep", "sweeps"]) {
        let automated = project.tracks.iter().any(|t| {
            t.volume_automation.is_active()
                || t.pan_automation.is_active()
                || t.send_automation.iter().any(|s| s.lane.is_active())
                || t.param_automation.iter().any(|p| p.lane.is_active())
        });
        found.push(("automation", automated));
    }
    found
}

/// Bars where each combination of parts plays, e.g. "1–4: Drums, Bell".
fn section_layout(shapes: &[PartShape], bars: usize) -> Vec<String> {
    let playing = |bar: usize| -> Vec<usize> {
        (0..shapes.len())
            .filter(|&i| shapes[i].bars.get(bar).is_some_and(|&b| b != 0))
            .collect()
    };
    let mut runs: Vec<(usize, usize, Vec<usize>)> = Vec::new();
    for bar in 0..bars {
        let set = playing(bar);
        match runs.last_mut() {
            Some((_, end, last)) if *last == set => *end = bar,
            _ => runs.push((bar, bar, set)),
        }
    }
    runs.iter()
        .map(|(a, b, set)| {
            let names = if set.is_empty() {
                "silence".to_owned()
            } else {
                set.iter()
                    .map(|&i| shapes[i].name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if a == b {
                format!("{}: {names}", a + 1)
            } else {
                format!("{}–{}: {names}", a + 1, b + 1)
            }
        })
        .collect()
}

/// Arrangement, development and melody: what separates a finished song from
/// a loop that passes beat_report.
fn craft_checks(card: &mut Card, shapes: &[PartShape], bars: usize, brief: &Brief) {
    // Sections: contiguous passages of playing parts that last 2+ bars.
    if bars >= 8 {
        let mut runs: Vec<(usize, usize, Vec<usize>)> = Vec::new();
        for bar in 0..bars {
            let set: Vec<usize> = (0..shapes.len())
                .filter(|&i| shapes[i].bars.get(bar).is_some_and(|&b| b != 0))
                .collect();
            match runs.last_mut() {
                Some((_, end, last)) if *last == set => *end = bar,
                _ => runs.push((bar, bar, set)),
            }
        }
        let sections = runs
            .iter()
            .filter(|(a, b, set)| !set.is_empty() && b - a + 1 >= 2)
            .count();
        card.add(
            "craft",
            "sections",
            8.,
            Some(match sections {
                0 | 1 => 0.,
                2 => 4.,
                _ => 8.,
            }),
            format!(
                "{sections} section passage(s) (3+ for full points): {}",
                section_layout(shapes, bars).join("; ")
            ),
        );
    } else {
        card.add("craft", "sections", 8., None, "Shorter than 8 bars.".into());
    }

    // Development: drums use 3+ different bars; pitched parts change between
    // 4-bar phrases.
    let mut eligible = 0;
    let mut passed = 0;
    let mut notes = Vec::new();
    for shape in shapes {
        let active = shape.bars.iter().filter(|&&b| b != 0).count();
        if active < 8 {
            continue;
        }
        eligible += 1;
        let (ok, what) = if shape.role == "drums" {
            let distinct: HashSet<u64> = shape.bars.iter().copied().filter(|&b| b != 0).collect();
            (
                distinct.len() >= 3,
                format!("{} different bars", distinct.len()),
            )
        } else {
            let phrases: HashSet<&[u64]> = shape
                .bars
                .chunks(4)
                .filter(|c| c.iter().any(|&b| b != 0))
                .collect();
            (
                phrases.len() >= 2,
                format!("{} different 4-bar phrase(s)", phrases.len()),
            )
        };
        passed += usize::from(ok);
        notes.push(format!(
            "{} {what}{}",
            shape.name,
            if ok { "" } else { " (repeats)" }
        ));
    }
    if eligible == 0 {
        card.add(
            "craft",
            "development",
            8.,
            None,
            "No part plays 8 bars or more.".into(),
        );
    } else {
        card.add(
            "craft",
            "development",
            8.,
            Some(8. * passed as f64 / eligible as f64),
            notes.join("; "),
        );
    }

    // Melody: a melodic top line that moves, not one repeated note.
    let melodic: Vec<&PartShape> = shapes.iter().filter(|s| s.role == "melodic").collect();
    if melodic.is_empty() {
        if brief.parts.iter().any(|p| p == "melodic") {
            card.add("craft", "melody", 8., Some(0.), "No melodic part.".into());
        } else {
            card.add(
                "craft",
                "melody",
                8.,
                None,
                "No melodic part asked for.".into(),
            );
        }
        return;
    }
    let best = melodic
        .iter()
        .map(|s| (s.name.as_str(), melody_stats(&s.top_line)))
        .max_by_key(|(_, m)| (m.passes(), m.distinct, m.turns))
        .expect("at least one melodic part");
    let (name, m) = best;
    card.add(
        "craft",
        "melody",
        8.,
        Some(if m.passes() { 8. } else { 0. }),
        format!(
            "{name}: {} pitches over {} semitones, most common note {}% of onsets, {} changes of direction \
             (want 4+ pitches, 5+ semitones, ≤50%, 2+ turns)",
            m.distinct, m.range, m.mode_pct, m.turns
        ),
    );
}

struct MelodyStats {
    distinct: usize,
    range: u8,
    mode_pct: usize,
    turns: usize,
}

impl MelodyStats {
    fn passes(&self) -> bool {
        self.distinct >= 4 && self.range >= 5 && self.mode_pct <= 50 && self.turns >= 2
    }
}

fn melody_stats(top: &[u8]) -> MelodyStats {
    let mut counts: HashMap<u8, usize> = HashMap::new();
    for &p in top {
        *counts.entry(p).or_default() += 1;
    }
    let (lo, hi) = (
        top.iter().min().copied().unwrap_or(0),
        top.iter().max().copied().unwrap_or(0),
    );
    // Direction changes, ignoring repeated notes.
    let mut turns = 0;
    let mut last_dir = 0i8;
    for w in top.windows(2) {
        let dir = (i16::from(w[1]) - i16::from(w[0])).signum() as i8;
        if dir != 0 {
            if last_dir != 0 && dir != last_dir {
                turns += 1;
            }
            last_dir = dir;
        }
    }
    MelodyStats {
        distinct: counts.len(),
        range: hi - lo,
        mode_pct: counts.values().max().copied().unwrap_or(0) * 100 / top.len().max(1),
        turns,
    }
}

/// No part buried: every sounding stem peaks within 24 dB of the loudest.
fn balance(card: &mut Card, audio: &Value) {
    let stems: Vec<(&str, f64)> = audio["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| {
            t["has_content_in_range"] == true
                && t["muted"] != true
                && t["audible_in_mix"] != false
                && t["wet_only"] != true
                && t["silent_warning"] != true
        })
        .filter_map(|t| Some((t["name"].as_str()?, t["peak_dbfs"].as_f64()?)))
        .filter(|(_, peak)| peak.is_finite())
        .collect();
    if stems.len() < 2 {
        card.add(
            "mix",
            "balance",
            4.,
            None,
            "Fewer than two sounding tracks.".into(),
        );
        return;
    }
    let loudest = stems.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
    let buried: Vec<String> = stems
        .iter()
        .filter(|(_, peak)| loudest - peak > 24.)
        .map(|(name, peak)| format!("{name} ({:.0} dB under)", loudest - peak))
        .collect();
    card.add(
        "mix",
        "balance",
        4.,
        Some(if buried.is_empty() { 4. } else { 0. }),
        if buried.is_empty() {
            "every part peaks within 24 dB of the loudest".into()
        } else {
            format!("buried: {}", buried.join(", "))
        },
    );
}

/// `Some(pass)` per rule, or `None` when the song has no 4/4 drum bars.
fn check_rule(rule: Rule, d: &DrumOnsets) -> (Rule, Option<bool>, String) {
    let near = |class: &[&str], bar: usize, at: u64, tol: u64| {
        d.hits
            .iter()
            .any(|&(c, b, t)| b == bar && class.contains(&c) && t.abs_diff(at) <= tol)
    };
    let back = ["snare", "clap"];
    let bars: Vec<usize> = (0..d.bar_lengths.len())
        .filter(|&b| d.bar_lengths[b] == FOUR_FOUR_BAR && d.hits.iter().any(|h| h.1 == b))
        .collect();
    if bars.is_empty() {
        return (rule, None, "no 4/4 drum bars".into());
    }
    let share = |pass: &dyn Fn(usize) -> bool, need: f64| {
        let n = bars.iter().filter(|&&b| pass(b)).count();
        let ok = n as f64 >= need * bars.len() as f64;
        (Some(ok), format!("{n} of {} drum bars", bars.len()))
    };
    let (ok, detail) = match rule {
        Rule::FourOnFloor => share(
            &|b| (0..4).all(|i| near(&["kick"], b, i * BEAT, NEAR)),
            0.75,
        ),
        Rule::Backbeat => share(
            &|b| near(&back, b, BEAT, NEAR) && near(&back, b, 3 * BEAT, NEAR),
            0.75,
        ),
        Rule::HalfTime => share(
            &|b| {
                near(&back, b, 2 * BEAT, NEAR)
                    && !(near(&back, b, BEAT, NEAR) && near(&back, b, 3 * BEAT, NEAR))
            },
            0.75,
        ),
        Rule::HatRolls => share(
            &|b| {
                let hats: Vec<u64> = d
                    .hits
                    .iter()
                    .filter(|&&(c, bar, _)| c == "hats" && bar == b)
                    .map(|h| h.2)
                    .collect();
                hats.windows(2).any(|w| (1..200).contains(&(w[1] - w[0])))
            },
            0.25,
        ),
        Rule::Feel => {
            let in_bars: Vec<_> = d.hits.iter().filter(|h| bars.contains(&h.1)).collect();
            let off = in_bars.iter().filter(|h| h.2 % (BEAT / 4) != 0).count();
            let pct = off * 100 / in_bars.len().max(1);
            (
                Some(pct >= 8),
                format!("{pct}% of drum hits off the 16th grid"),
            )
        }
        Rule::TwoStep => share(
            &|b| near(&["kick"], b, 0, NEAR) && near(&["kick"], b, 2 * BEAT + BEAT / 2, 60),
            0.5,
        ),
        Rule::Dembow => share(
            &|b| {
                let class = ["snare", "clap", "percussion"];
                [3, 6, 11, 14]
                    .iter()
                    .filter(|&&s| near(&class, b, s * BEAT / 4, NEAR))
                    .count()
                    >= 3
            },
            0.75,
        ),
    };
    (rule, ok, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_in_common_spellings() {
        assert_eq!(parse_key("F minor"), Some((5, true)));
        assert_eq!(parse_key("Fm"), Some((5, true)));
        assert_eq!(parse_key("F# min"), Some((6, true)));
        assert_eq!(parse_key("Ab major"), Some((8, false)));
        assert_eq!(parse_key("A♭"), Some((8, false)));
        assert_eq!(parse_key("Bb"), Some((10, false)));
        assert_eq!(parse_key("B"), Some((11, false)));
        assert_eq!(parse_key("Cb major"), Some((11, false)));
        assert_eq!(parse_key("H minor"), None);
        assert_eq!(parse_key("C dorian"), None);
    }

    #[test]
    fn briefs_reject_what_the_scorer_cannot_grade() {
        let ok = Brief {
            genre: Some("Boom Bap".into()),
            key: Some("F minor".into()),
            parts: vec!["drums".into(), "bass".into()],
            ..Brief::default()
        };
        assert_eq!(ok.validate(), Ok(()));
        for bad in [
            Brief {
                genre: Some("polka".into()),
                ..Brief::default()
            },
            Brief {
                bpm: Some([140., 120.]),
                ..Brief::default()
            },
            Brief {
                key: Some("F lydian".into()),
                ..Brief::default()
            },
            Brief {
                parts: vec!["vocals".into()],
                ..Brief::default()
            },
            Brief {
                features: vec!["autotune".into()],
                ..Brief::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}

#[cfg(test)]
mod claim_tests {
    use super::mentions;

    #[test]
    fn negated_mentions_are_not_claims() {
        let slides = ["slide", "sliding", "glide"];
        for said in [
            "Sliding 808s under dark piano.",
            "The 808 slides into each downbeat, no reverb.",
            "No reverb; the 808 glides between notes.",
        ] {
            assert!(mentions(said, &slides), "{said}");
        }
        for denied in [
            "The 808s do not slide, and the bounce is at -14 LUFS.",
            "The 808s don't slide.",
            "A drill beat without slides or glides.",
            "Straight 808 notes rather than slides.",
            "No glides yet: the bass holds each note.",
        ] {
            assert!(!mentions(denied, &slides), "{denied}");
        }
    }
}
