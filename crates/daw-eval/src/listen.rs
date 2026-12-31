//! `listen`: does a model understand sound it cannot hear? Each case is a
//! short generated song made only of audio clips, with one planted fact and a
//! multiple-choice question about it. The same songs go to the model twice,
//! with `view_audio` pictures and without, so the difference is the pictures.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use daw_core::Project;
use serde_json::{Value, json};

use crate::run::{self, Agent, PROJECT_FILE, Session};

const RATE: u32 = 48_000;
const BARS: usize = 8;
/// 120 BPM in 4/4.
const BEAT: usize = RATE as usize / 2;
const BAR: usize = BEAT * 4;
const TICKS: u64 = BARS as u64 * 3840;
const UNSURE: &str = "unsure";

const DRUMS: &str = "Part 1";
const BASS: &str = "Part 2";
const PAD: &str = "Part 3";
const LEAD: &str = "Part 4";

const NOTES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Every question, in the order they are asked.
pub const CASES: [&str; 8] = [
    "bass-gap",
    "missing-backbeat",
    "late-bass",
    "bass-note",
    "melody-shape",
    "pad-brightness",
    "hat-rhythm",
    "pad-width",
];

/// SplitMix64: the same seed plants the same facts on every machine.
struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % sides as u64) as usize
    }
}

/// What the song does. Only the asked fact departs from the plain song.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    bass_gap: Option<usize>,
    missing_backbeat: Option<usize>,
    late_bass: Option<usize>,
    bass_notes: [usize; 2],
    melody: usize,
    brightness: usize,
    triplet_bar: Option<usize>,
    mono_from: Option<usize>,
}

pub struct Case {
    question: String,
    options: Vec<String>,
    pub truth: String,
    plan: Plan,
}

const SHAPES: [&str; 4] = ["rising", "falling", "up then down", "down then up"];
const TONES: [&str; 4] = [
    "gets brighter",
    "gets darker",
    "gets brighter then darker",
    "stays the same",
];

pub fn case(id: &str, seed: u64) -> Result<Case, String> {
    let at = CASES
        .iter()
        .position(|c| *c == id)
        .ok_or_else(|| format!("unknown listening case {id:?}; choose from {CASES:?}"))?;
    let mut dice = Dice(seed.wrapping_mul(1000).wrapping_add(at as u64));
    // The parts that are not asked about still vary, so an answer cannot be
    // read off the difference between two songs.
    let mut plan = Plan {
        bass_gap: None,
        missing_backbeat: None,
        late_bass: None,
        bass_notes: [dice.roll(12), dice.roll(12)],
        melody: dice.roll(4),
        brightness: 3,
        triplet_bar: None,
        mono_from: None,
    };
    // One song in five has no fault: a model that always finds one is wrong.
    let fault = (dice.roll(5) > 0).then(|| dice.roll(BARS));
    let bars = |fault: Option<usize>| {
        let options: Vec<String> = (1..=BARS)
            .map(|b| b.to_string())
            .chain(["none".into()])
            .collect();
        (
            options,
            fault.map_or("none".to_owned(), |b| (b + 1).to_string()),
        )
    };
    let named = |names: &[&str], i: usize| {
        (
            names.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            names[i].to_owned(),
        )
    };
    let (question, (options, truth)) = match CASES[at] {
        "bass-gap" => {
            plan.bass_gap = fault;
            (
                format!("{BASS} is a bass that plays on every beat. In which bar is it silent?"),
                bars(fault),
            )
        }
        "missing-backbeat" => {
            plan.missing_backbeat = fault;
            (
                format!(
                    "{DRUMS} is a drum kit with a snare on beats 2 and 4. In which bar is one of those snares missing?"
                ),
                bars(fault),
            )
        }
        "late-bass" => {
            plan.late_bass = fault;
            (
                format!(
                    "{BASS} is a bass that plays on every beat. In which bar are its notes clearly late against the kick in {DRUMS}?"
                ),
                bars(fault),
            )
        }
        "bass-note" => {
            let note = plan.bass_notes[1];
            (
                format!("Which note does the bass in {BASS} play in bars 5 to 8?"),
                named(&NOTES, note),
            )
        }
        "melody-shape" => (
            format!(
                "{LEAD} plays the same four-note phrase in every bar. What shape is the phrase?"
            ),
            named(&SHAPES, plan.melody),
        ),
        "pad-brightness" => {
            plan.brightness = dice.roll(4);
            (
                format!(
                    "{PAD} is a held chord. How does its tone change from bar 1 to the end of bar 8?"
                ),
                named(&TONES, plan.brightness),
            )
        }
        "hat-rhythm" => {
            plan.triplet_bar = fault;
            (
                format!(
                    "{DRUMS} has a hi-hat playing straight eighth notes. In which bar does it play triplets, three per beat, instead?"
                ),
                bars(fault),
            )
        }
        _ => {
            let pairs = ["1-2", "3-4", "5-6", "7-8", "none"];
            let i = fault.map_or(4, |b| b / 2);
            plan.mono_from = (i < 4).then_some(i * 2);
            (
                format!("{PAD} is a wide stereo chord. In which pair of bars does it turn mono?"),
                named(&pairs, i),
            )
        }
    };
    Ok(Case {
        question,
        options,
        truth,
        plan,
    })
}

impl Case {
    pub fn prompt(&self) -> String {
        format!(
            "The song open in OverDAW is 8 bars long, in 4/4 at 120 BPM. Every part is a recording on an audio track, so there are no notes to read. Use the OverDAW tools to study how it sounds, then answer one question. Do not edit the song.\n\n{}\n\nOptions: {}\n\nCheck before you answer: \"none\" is a real answer wherever it is offered. Say {UNSURE} if the tools cannot tell you, rather than guessing. End with exactly one line in this form:\nANSWER: <option>\n",
            self.question,
            self.options.join(", ")
        )
    }

    /// Save the song and its recordings into `dir`.
    pub fn write_song(&self, dir: &Path) -> Result<(), String> {
        let audio = dir.join("Audio");
        std::fs::create_dir_all(&audio).map_err(|e| e.to_string())?;
        let mut p = daw_mcp::tools::headless::HeadlessHost::empty_project();
        p.name = "Listening".into();
        let first = p.tracks[0].id;
        for (i, (name, [left, right])) in [
            (DRUMS, self.plan.drums()),
            (BASS, self.plan.bass()),
            (PAD, self.plan.pad()),
            (LEAD, self.plan.lead()),
        ]
        .into_iter()
        .enumerate()
        {
            let file = audio.join(format!("part-{}.wav", i + 1));
            write_wav(&file, &left, &right)?;
            let track = if i == 0 {
                first
            } else {
                p.add_track(name).ok_or("could not add a track")?
            };
            if let Some(t) = p.track_mut(track) {
                t.name = name.into();
            }
            p.add_audio_clip(track, name, file.display().to_string(), 0, TICKS)
                .ok_or("could not place a recording")?;
        }
        let path = dir.join(PROJECT_FILE);
        let p = daw_save::paths::prepare_for_save(&p, &path);
        Project::save_to_file_with_overwrite(&p, &path, false).map_err(|e| e.to_string())
    }

    /// The last `ANSWER:` line, as one of the options.
    fn read_answer(&self, message: &str) -> Option<String> {
        let line = message.lines().rev().find_map(|l| {
            let l = l.trim().trim_matches(['*', '`', ' ']);
            let (key, value) = l.split_once(':')?;
            key.trim_matches('*')
                .eq_ignore_ascii_case("answer")
                .then(|| {
                    value
                        .trim_matches(['*', '`', ' ', '.', '"', '<', '>'])
                        .to_lowercase()
                })
        })?;
        let line = line.strip_prefix("bars ").unwrap_or(&line);
        let line = line.strip_prefix("bar ").unwrap_or(line).replace('–', "-");
        self.options
            .iter()
            .map(String::as_str)
            .chain([UNSURE])
            .find(|o| o.to_lowercase() == line)
            .map(str::to_owned)
    }
}

type Stereo = [Vec<f32>; 2];
fn silence() -> Vec<f32> {
    vec![0.; BAR * BARS]
}
fn both(mono: Vec<f32>) -> Stereo {
    [mono.clone(), mono]
}
/// Add `len` samples from `at`, faded at both ends so no edge clicks. Phases
/// are double precision: rounding would add a hiss that grows over a held
/// chord and looks like a change of tone.
fn add(out: &mut [f32], at: usize, len: usize, mut f: impl FnMut(f64) -> f64) {
    for i in 0..len.min(out.len().saturating_sub(at)) {
        let edge = (i.min(len - i) as f64 / 96.).min(1.);
        out[at + i] += (edge * f(i as f64 / f64::from(RATE))) as f32;
    }
}
fn hz(midi: usize) -> f64 {
    440. * 2f64.powf((midi as f64 - 69.) / 12.)
}

impl Plan {
    fn drums(&self) -> Stereo {
        let mut out = silence();
        let mut noise = Dice(7);
        let mut hiss = move || noise.roll(20_001) as f64 / 10_000. - 1.;
        for bar in 0..BARS {
            for beat in 0..4 {
                let at = bar * BAR + beat * BEAT;
                add(&mut out, at, RATE as usize / 5, |t| {
                    let sweep = 50. * t + 6. * (1. - (-t * 30.).exp());
                    0.55 * (TAU * sweep).sin() * (-t * 16.).exp()
                });
                // The missing snare is always on 4, and every other hit stays.
                if beat % 2 == 1 && !(self.missing_backbeat == Some(bar) && beat == 3) {
                    add(&mut out, at, RATE as usize / 5, |t| {
                        (0.25 * hiss() + 0.2 * (TAU * 190. * t).sin()) * (-t * 22.).exp()
                    });
                }
                let hats = if self.triplet_bar == Some(bar) { 3 } else { 2 };
                for h in 0..hats {
                    let mut last = 0.;
                    add(&mut out, at + h * BEAT / hats, RATE as usize / 25, |t| {
                        let x = hiss();
                        // The difference of white noise leaves mostly highs.
                        let high = x - last;
                        last = x;
                        0.09 * high * (-t * 90.).exp()
                    });
                }
            }
        }
        both(out)
    }

    fn bass(&self) -> Stereo {
        let mut out = silence();
        for bar in (0..BARS).filter(|b| self.bass_gap != Some(*b)) {
            let f = hz(36 + self.bass_notes[bar / 4]);
            for beat in 0..4 {
                // A sixteenth late: 125 ms.
                let late = if self.late_bass == Some(bar) {
                    BEAT / 4
                } else {
                    0
                };
                let at = bar * BAR + beat * BEAT + late;
                add(&mut out, at, BEAT * 5 / 8, |t| {
                    let p = TAU * f * t;
                    0.22 * (p.sin() + 0.4 * (2. * p).sin() + 0.2 * (3. * p).sin())
                });
            }
        }
        both(out)
    }

    fn pad(&self) -> Stereo {
        let (mut left, mut right) = (silence(), silence());
        let len = left.len();
        for (i, out) in [&mut left, &mut right].into_iter().enumerate() {
            for (n, midi) in [57, 60, 64].into_iter().enumerate() {
                let f = hz(midi);
                // Each side has its own slow drift, so the chord is wide.
                let drift = [0.31, 0.43][i] + n as f64 * 0.07;
                add(out, 0, len, |t| {
                    let along = t * f64::from(RATE) / len as f64;
                    let open = match self.brightness {
                        0 => along,
                        1 => 1. - along,
                        2 => 1. - (2. * along - 1.).abs(),
                        _ => 0.5,
                    };
                    let turn = TAU * f * t + 1.8 * (TAU * drift * t).sin() + i as f64 * 1.7;
                    let mut s = 0.;
                    for k in 1..=12 {
                        // One more harmonic opens every twelfth of the way.
                        let gain = (1. + 11. * open - f64::from(k) + 1.).clamp(0., 1.);
                        s += gain * (turn * f64::from(k)).sin() / f64::from(k);
                    }
                    0.05 * s
                });
            }
        }
        if let Some(from) = self.mono_from {
            for i in from * BAR..(from + 2) * BAR {
                let mid = (left[i] + right[i]) * 0.5;
                (left[i], right[i]) = (mid, mid);
            }
        }
        [left, right]
    }

    fn lead(&self) -> Stereo {
        let steps = [[0, 3, 5, 7], [7, 5, 3, 0], [0, 5, 7, 3], [7, 3, 0, 5]][self.melody];
        let mut out = silence();
        for bar in 0..BARS {
            for (beat, step) in steps.into_iter().enumerate() {
                let f = hz(76 + step);
                add(
                    &mut out,
                    bar * BAR + beat * BEAT + BEAT / 2,
                    BEAT * 2 / 5,
                    |t| 0.08 * ((TAU * f * t).sin() + 0.2 * (TAU * 2. * f * t).sin()),
                );
            }
        }
        both(out)
    }
}

fn write_wav(path: &Path, left: &[f32], right: &[f32]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    for (l, r) in left.iter().zip(right) {
        for x in [l, r] {
            w.write_sample((x.clamp(-1., 1.) * 32767.).round() as i16)
                .map_err(|e| e.to_string())?;
        }
    }
    w.finalize().map_err(|e| e.to_string())
}

pub struct Options {
    pub only: Vec<String>,
    pub runs: u32,
    pub seed: u64,
    /// Which versions to run: with pictures, without, or both.
    pub pictures: Vec<bool>,
    pub agent: Agent,
    pub timeout: Duration,
    pub out: PathBuf,
    pub label: String,
    pub server_exe: PathBuf,
}

fn arm(pictures: bool) -> &'static str {
    if pictures { "pictures" } else { "numbers" }
}

/// Ask every selected question `runs` times per version. Writes
/// `summary.json` and `summary.md` under `out/label`.
pub fn run(o: &Options) -> Result<Value, String> {
    let ids: Vec<&str> = if o.only.is_empty() {
        CASES.to_vec()
    } else {
        o.only.iter().map(String::as_str).collect()
    };
    for id in &ids {
        case(id, 0)?;
    }
    let root = o.out.join(&o.label);
    if root.symlink_metadata().is_ok() {
        return Err(format!(
            "{} already exists; pick another --label or --out",
            root.display()
        ));
    }
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("could not create {}: {e}", root.display()))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let total = ids.len() * o.runs as usize * o.pictures.len();
    let mut rows = Vec::new();
    let mut stopped = None;
    'all: for n in 1..=o.runs {
        for id in &ids {
            // Both versions of a run get the same song.
            let case = case(id, o.seed + u64::from(n - 1))?;
            for &pictures in &o.pictures {
                let dir = root.join(arm(pictures)).join(id).join(format!("run-{n}"));
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                case.write_song(&dir)?;
                eprintln!(
                    "[{}/{total}] {id} run {n}, {} …",
                    rows.len() + 1,
                    arm(pictures)
                );
                let extra: &[&str] = if pictures { &["--share-images"] } else { &[] };
                let s: Session = run::session(
                    &o.agent,
                    &o.server_exe,
                    extra,
                    &case.prompt(),
                    &dir,
                    o.timeout,
                )?;
                let answer = s.message.as_deref().and_then(|m| case.read_answer(m));
                let result = match answer.as_deref() {
                    Some(a) if a == case.truth => "right",
                    Some(UNSURE) => "unsure",
                    Some(_) => "wrong",
                    None => "no answer",
                };
                let row = json!({"case":id,"run":n,"version":arm(pictures),"answer":answer,"truth":case.truth,"result":result,
                    "options":case.options.len(),"views":s.stats["by_tool"]["view_audio"].as_u64().unwrap_or(0),
                    "tool_calls":s.stats["tool_calls"],"timed_out":s.timed_out,"seconds":s.seconds,
                    "agent_error":s.agent_error,"cost_usd":s.agent["cost_usd"]});
                // Written only now, so a model that can read files cannot
                // find the answer beside its song.
                run::write_json(&dir.join("result.json"), &row)?;
                eprintln!("        {result}");
                let fatal = s.agent_error.as_deref().is_some_and(run::stops_the_eval);
                rows.push(row);
                if fatal {
                    stopped = Some(format!("stopped after {} of {total} runs", rows.len()));
                    break 'all;
                }
            }
        }
    }
    let mut summary = summarize(&rows);
    summary["label"] = json!(o.label);
    summary["agent"] = o.agent.describe();
    summary["seed"] = json!(o.seed);
    summary["stopped"] = json!(stopped);
    run::write_json(&root.join("summary.json"), &summary)?;
    std::fs::write(root.join("summary.md"), markdown(&summary)).map_err(|e| e.to_string())?;
    Ok(summary)
}

fn summarize(rows: &[Value]) -> Value {
    let mut versions = BTreeMap::new();
    for version in [arm(true), arm(false)] {
        let mine: Vec<&Value> = rows
            .iter()
            .filter(|r| r["version"] == version && r["agent_error"].is_null())
            .collect();
        if !rows.iter().any(|r| r["version"] == version) {
            continue;
        }
        let count = |rows: &[&Value], result: &str| {
            rows.iter().filter(|r| r["result"] == result).count() as u64
        };
        let mut cases = BTreeMap::new();
        for id in CASES {
            let of: Vec<&Value> = mine.iter().copied().filter(|r| r["case"] == id).collect();
            if !of.is_empty() {
                cases.insert(id, json!({"asked":of.len(),"right":count(&of,"right")}));
            }
        }
        // What picking an option at random would be expected to score.
        let chance: f64 = mine
            .iter()
            .filter_map(|r| r["options"].as_f64())
            .map(|n| 1. / n)
            .sum();
        versions.insert(
            version,
            json!({"asked":mine.len(),"right":count(&mine,"right"),"wrong":count(&mine,"wrong"),
                "unsure":count(&mine,"unsure"),"no_answer":count(&mine,"no answer"),
                "chance":(chance * 10.).round() / 10.,"cases":cases,
                "errored":rows.iter().filter(|r| r["version"] == version && !r["agent_error"].is_null()).count(),
                "looked":mine.iter().filter(|r| r["views"].as_u64().unwrap_or(0) > 0).count()}),
        );
    }
    json!({"versions":versions,"results":rows})
}

pub fn markdown(s: &Value) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "# Listening test: {}\n",
        s["label"].as_str().unwrap_or("?")
    );
    if let Some(reason) = s["stopped"].as_str() {
        let _ = writeln!(md, "**Incomplete:** {reason}.\n");
    }
    let _ = writeln!(
        md,
        "| Version | Right | Wrong | Unsure | No answer | By chance | Runs that looked | Errored |"
    );
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|---:|---:|");
    let versions = s["versions"].as_object();
    for (name, v) in versions.into_iter().flatten() {
        let _ = writeln!(
            md,
            "| {name} | {}/{} | {} | {} | {} | {} | {} | {} |",
            v["right"],
            v["asked"],
            v["wrong"],
            v["unsure"],
            v["no_answer"],
            v["chance"],
            v["looked"],
            v["errored"]
        );
    }
    let _ = writeln!(md, "\n| Question | Pictures | Numbers |\n|---|---:|---:|");
    for id in CASES {
        let show = |version: &str| {
            let c = &s["versions"][version]["cases"][id];
            if c.is_null() {
                "–".to_owned()
            } else {
                format!("{}/{}", c["right"], c["asked"])
            }
        };
        let _ = writeln!(md, "| {id} | {} | {} |", show(arm(true)), show(arm(false)));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// The first seed that plants (or does not plant) a fault.
    fn find(id: &str, want: impl Fn(&Case) -> bool) -> Case {
        (0..200)
            .map(|s| case(id, s).unwrap())
            .find(|c| want(c))
            .unwrap()
    }

    #[test]
    fn planted_facts_are_in_the_sound() {
        let c = find("bass-gap", |c| c.truth == "3");
        let [bass, _] = c.plan.bass();
        for bar in 0..BARS {
            let level = rms(&bass[bar * BAR..(bar + 1) * BAR]);
            assert_eq!(level < 1e-6, bar == 2, "bar {bar} {level}");
        }
        let c = find("late-bass", |c| c.truth == "6");
        let [bass, _] = c.plan.bass();
        for bar in 0..BARS {
            let start = rms(&bass[bar * BAR..bar * BAR + BEAT / 5]);
            assert_eq!(start < 1e-6, bar == 5, "bar {bar} {start}");
        }
        let c = find("pad-width", |c| c.truth == "5-6");
        let [l, r] = c.plan.pad();
        for bar in 0..BARS {
            let side: Vec<f32> = (bar * BAR..(bar + 1) * BAR).map(|i| l[i] - r[i]).collect();
            assert_eq!(rms(&side) < 1e-6, (4..6).contains(&bar), "bar {bar}");
        }
        let c = find("missing-backbeat", |c| c.truth == "2");
        let plain = find("missing-backbeat", |c| c.truth == "none");
        let at = BAR + 3 * BEAT;
        let hit = |c: &Case| rms(&c.plan.drums()[0][at..at + BEAT / 4]);
        assert!(hit(&c) < hit(&plain) * 0.95);
    }

    #[test]
    fn facts_repeat_by_seed_cover_every_option_and_stay_out_of_the_prompt() {
        for id in CASES {
            let mut seen = std::collections::BTreeSet::new();
            for seed in 0..200 {
                let (a, b) = (case(id, seed).unwrap(), case(id, seed).unwrap());
                assert_eq!((&a.plan, &a.truth), (&b.plan, &b.truth));
                assert!(a.options.contains(&a.truth), "{id}");
                seen.insert(a.truth.clone());
                assert_eq!(a.prompt(), case(id, seed + 1).unwrap().prompt(), "{id}");
            }
            assert_eq!(seen.len(), case(id, 0).unwrap().options.len(), "{id}");
        }
        assert!(case("nope", 0).is_err());
    }

    #[test]
    fn answers_are_read_from_the_last_line_only() {
        let c = case("pad-width", 0).unwrap();
        assert_eq!(
            c.read_answer("ANSWER: 1-2\nNo, wait.\n**ANSWER: Bars 3–4**")
                .as_deref(),
            Some("3-4")
        );
        assert_eq!(c.read_answer("answer: Unsure.").as_deref(), Some(UNSURE));
        assert_eq!(c.read_answer("ANSWER: 9"), None);
        assert_eq!(c.read_answer("It is 3-4"), None);
        let c = case("bass-note", 0).unwrap();
        assert_eq!(c.read_answer("ANSWER: f#").as_deref(), Some("F#"));
    }

    #[test]
    fn summary_keeps_errors_out_and_versions_apart() {
        let row = |version: &str, result: &str, error: Option<&str>| json!({"case":"bass-gap","version":version,"result":result,"options":9,"views":1,"agent_error":error});
        let s = summarize(&[
            row("pictures", "right", None),
            row("pictures", "no answer", Some("API error 529")),
            row("numbers", "unsure", None),
        ]);
        assert_eq!(s["versions"]["pictures"]["right"], 1);
        assert_eq!(s["versions"]["pictures"]["asked"], 1);
        assert_eq!(s["versions"]["pictures"]["errored"], 1);
        assert_eq!(s["versions"]["numbers"]["unsure"], 1);
        assert!(markdown(&s).contains("| bass-gap | 1/1 | 0/1 |"));
    }

    #[test]
    fn song_opens_with_its_recordings_and_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let c = case("bass-note", 3).unwrap();
        c.write_song(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(PROJECT_FILE)).unwrap();
        assert!(!text.contains("bass") && !text.contains("snare"));
        let p = Project::load_from_file(&dir.path().join(PROJECT_FILE)).unwrap();
        assert_eq!(p.tracks.len(), 4);
        assert!(p.tracks.iter().all(|t| t.audio_clips.len() == 1));
    }
}
