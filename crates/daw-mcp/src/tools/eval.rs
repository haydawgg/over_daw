//! Beat evals: grade a finished project against a brief, so changes to the
//! co-producer can be measured across models and commits.
//!
//! A scorecard has four categories. Checks that do not apply (no key in the
//! brief, no bounce, no session log) are left out of the total, so the score
//! is always earned / available, 0–100.
//! - craft (40): `beat_report` warnings over the whole song.
//! - brief (30): tempo, key, length, required parts and the genre's groove.
//! - mix (20): an offline bounce is audible, has headroom, sensible loudness
//!   and no silent tracks.
//! - process (10): the model checked its work and applied what it staged.

use super::beat_report::{self, DrumOnsets};
use super::*;
use serde::Deserialize;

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
}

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
        Ok(())
    }
}

/// Parses "F minor", "Fm", "F# min", "Ab major", "A♭ maj" into (pitch class, minor).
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

/// Grades `project` against `brief`.
///
/// `session` is the serve log summary (tool calls, errors, beat_report calls,
/// pending preview); `audio` is a `bounce_and_analyze` result. Leave either
/// out to skip that category.
#[must_use]
pub fn score(
    project: &Project,
    brief: &Brief,
    session: Option<&Value>,
    audio: Option<&Result<Value, String>>,
) -> Value {
    let mut card = Card::default();
    let report = beat_report::report(project, &Map::new()).unwrap_or_else(|e| json!({"error":e}));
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

    // Craft: each beat_report warning costs 6 of 40 points.
    let n = report["warnings"].as_u64().unwrap_or(warnings.len() as u64);
    if bars == 0 {
        card.add(
            "craft",
            "beat_report",
            40.,
            Some(0.),
            "Nothing was written.".into(),
        );
    } else {
        card.add(
            "craft",
            "beat_report",
            40.,
            Some(40. - 6. * n as f64),
            if n == 0 {
                "No beat_report warnings.".into()
            } else {
                format!("{n} beat_report warning(s): {}", warnings.join(", "))
            },
        );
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
            6.,
            Some(if bars > 0 && (lo..=hi).contains(&bpm) {
                6.
            } else {
                0.
            }),
            format!("{bpm:.1} BPM, wanted {lo:.0}–{hi:.0}"),
        ),
        None => card.add("brief", "tempo", 6., None, "No tempo asked for.".into()),
    }
    let estimate = report["key_estimate"].as_str();
    match brief.key.as_deref().and_then(parse_key) {
        Some((root, minor)) => {
            let got = estimate.and_then(parse_key);
            let earned = match got {
                Some(k) if k == (root, minor) => 6.,
                // Relative major/minor share every note.
                Some((r, m))
                    if m != minor
                        && (if minor {
                            (root + 3) % 12
                        } else {
                            (root + 9) % 12
                        }) == r =>
                {
                    3.
                }
                _ => 0.,
            };
            card.add(
                "brief",
                "key",
                6.,
                Some(earned),
                format!(
                    "estimated {}, wanted {}",
                    estimate.unwrap_or("no key"),
                    brief.key.as_deref().unwrap_or_default()
                ),
            );
        }
        None => card.add("brief", "key", 6., None, "No key asked for.".into()),
    }
    match brief.min_bars {
        Some(min) if min > 0 => card.add(
            "brief",
            "length",
            6.,
            Some(6. * (bars as f64 / min as f64).min(1.)),
            format!("{bars} bar(s), wanted at least {min}"),
        ),
        _ => card.add("brief", "length", 6., None, "No length asked for.".into()),
    }
    if brief.parts.is_empty() {
        card.add("brief", "parts", 6., None, "No parts asked for.".into());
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
            6.,
            Some(6. * have as f64 / brief.parts.len() as f64),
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
                    6.,
                    Some(0.),
                    format!("{}: {detail}", g.name),
                );
            } else {
                card.add(
                    "brief",
                    "groove",
                    6.,
                    Some(6. * passed as f64 / applicable.len() as f64),
                    format!("{}: {detail}", g.name),
                );
            }
        }
        None => card.add("brief", "groove", 6., None, "No genre asked for.".into()),
    }

    // Mix.
    match audio {
        Some(Ok(a)) => {
            let mix = &a["mix"];
            let lufs = mix["integrated_lufs"].as_f64();
            let peak = mix["peak_dbfs"].as_f64().unwrap_or(f64::NEG_INFINITY);
            let clipped = mix["clipped"].as_bool().unwrap_or(false);
            let audible = lufs.is_some_and(|l| l > -40.);
            card.add(
                "mix",
                "audible",
                5.,
                Some(if audible { 5. } else { 0. }),
                match lufs {
                    Some(l) => format!("{l:.1} LUFS integrated"),
                    None => "the bounce is silent".into(),
                },
            );
            card.add(
                "mix",
                "headroom",
                5.,
                Some(if audible && peak <= -0.3 && !clipped {
                    5.
                } else {
                    0.
                }),
                format!(
                    "peak {peak:.1} dBFS{}",
                    if clipped { ", clipped" } else { "" }
                ),
            );
            let loud = lufs.map_or(0., |l| {
                if (-18. ..=-7.).contains(&l) {
                    5.
                } else if (-21. ..=-4.).contains(&l) {
                    2.5
                } else {
                    0.
                }
            });
            card.add(
                "mix",
                "loudness",
                5.,
                Some(if audible { loud } else { 0. }),
                "target −18 to −7 LUFS for a beat draft".into(),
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
                5.,
                Some(if silent.is_empty() && audible { 5. } else { 0. }),
                if silent.is_empty() {
                    "every track with notes makes sound".into()
                } else {
                    format!("silent: {}", silent.join(", "))
                },
            );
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
            let checked = s["beat_report_calls"].as_u64().unwrap_or(0);
            let pending = s["pending_preview"].as_bool().unwrap_or(false);
            card.add(
                "process",
                "checked_work",
                3.,
                Some(if checked > 0 { 3. } else { 0. }),
                format!("beat_report called {checked} time(s)"),
            );
            card.add(
                "process",
                "applied_previews",
                4.,
                Some(if pending || calls == 0 { 0. } else { 4. }),
                if pending {
                    "a staged preview was never applied".into()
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
        }
        None => card.add("process", "session", 10., None, "No session log.".into()),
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
        },
    })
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
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
