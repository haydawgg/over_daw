//! How close [`daw_transcribe::beats`] comes to beats that are known.
//!
//! The performances are made up here, each from a curve of true beats with
//! human timing on top, so every beat has a right answer. The quick checks
//! run with the other tests. The full table, with whole songs and an
//! optional folder of recorded drumming, prints with
//!
//! ```text
//! cargo test --release -p daw-transcribe --test beat_accuracy -- --ignored --nocapture
//! ```
//!
//! For recordings, set `OVERDAW_BEATS` to a folder holding `list.csv` with
//! `file,bpm,...` rows of performances that were played to a click from
//! time zero, such as Google's Groove MIDI Dataset.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::AtomicBool;

use daw_transcribe::{
    AudioBuffer,
    beats::{Beat, BeatFinder, SURE, Search},
    extract_tempo_points,
    transcribe::estimate_tempo_and_phase,
};

const RATE: u32 = 32_000;

struct Dice(u64);
impl Dice {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
    /// Roughly a bell curve with this spread.
    fn around(&mut self, spread: f64) -> f64 {
        ((0..6).map(|_| self.next()).sum::<f64>() - 3.0) * spread * 1.414
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Player {
    Drums,
    Strum,
    Picked,
    Piano,
    Bowed,
    Sung,
    /// Chords and singing at once, as a songwriter records.
    Songwriter,
}

#[derive(Clone, Copy)]
enum Feel {
    Steady,
    /// From the first tempo to this many times it.
    Ramp(f64),
    /// Swings by this fraction, over this many seconds.
    Sway(f64, f64),
    /// Wanders, by this much a beat.
    Wander(f64),
    /// Changes speed at once, halfway.
    Jump(f64),
    /// No beat at all: each gap is its own length.
    Free,
}

struct Take {
    name: &'static str,
    player: Player,
    bpm: f64,
    beats_per_bar: usize,
    /// Attacks per beat: 2 for eighths, 3 for a compound beat.
    split: usize,
    secs: f64,
    feel: Feel,
    /// Spread of each attack around where it belongs, in milliseconds.
    loose: f64,
    /// Silence before the first attack.
    lead: f64,
    /// Attacks before the first downbeat.
    pickup: usize,
    /// A stop of this many seconds, halfway.
    pause: f64,
}

const TAKE: Take = Take {
    name: "",
    player: Player::Drums,
    bpm: 100.0,
    beats_per_bar: 4,
    split: 2,
    secs: 30.0,
    feel: Feel::Steady,
    loose: 8.0,
    lead: 0.4,
    pickup: 0,
    pause: 0.0,
};

struct Made {
    audio: AudioBuffer,
    /// The true beats, and which of them start bars.
    beats: Vec<f64>,
    downbeat: usize,
}

fn add(out: &mut [f32], at: f64, secs: f64, mut voice: impl FnMut(f64) -> f64) {
    let start = (at * f64::from(RATE)).round().max(0.0) as usize;
    let count = (secs * f64::from(RATE)) as usize;
    for i in 0..count {
        let Some(slot) = out.get_mut(start + i) else {
            break;
        };
        *slot += voice(i as f64 / f64::from(RATE)) as f32;
    }
}

fn string(out: &mut [f32], dice: &mut Dice, at: f64, midi: f64, level: f64, secs: f64) {
    // A plucked string: noise going round a delay line.
    let hz = 440.0 * ((midi - 69.0) / 12.0).exp2();
    let size = (f64::from(RATE) / hz).round() as usize;
    let mut line: Vec<f64> = (0..size).map(|_| dice.next() * 2.0 - 1.0).collect();
    for _ in 0..2 {
        for i in 0..size {
            line[i] = 0.5 * (line[i] + line[(i + 1) % size]);
        }
    }
    let mut i = 0;
    add(out, at, secs, |t| {
        let v = line[i];
        line[i] = 0.4975 * (line[i] + line[(i + 1) % size]);
        i = (i + 1) % size;
        let release = ((secs - t) / 0.03).min(1.0);
        v * level * release
    });
}

fn hammer(out: &mut [f32], at: f64, midi: f64, level: f64, secs: f64) {
    let hz = 440.0 * ((midi - 69.0) / 12.0).exp2();
    add(out, at, secs, |t| {
        let rise = (t / 0.004).min(1.0);
        let release = ((secs - t) / 0.05).min(1.0);
        let mut v = 0.0;
        for k in 1..=7 {
            let k = f64::from(k);
            v += (std::f64::consts::TAU * hz * k * (1.0 + 0.0004 * k * k) * t).sin()
                * (-t * (1.5 + k * 1.3)).exp()
                / (k * k.sqrt());
        }
        v * level * rise * release
    });
}

/// A held tone that swells in, with vibrato.
fn held(out: &mut [f32], at: f64, midi: f64, level: f64, secs: f64, rise: f64, bright: f64) {
    let hz = 440.0 * ((midi - 69.0) / 12.0).exp2();
    let mut phase = 0.0;
    add(out, at, secs, |t| {
        let wobble = 0.006 * (std::f64::consts::TAU * 5.4 * t).sin() * (t / 0.3).min(1.0);
        phase += std::f64::consts::TAU * hz * (1.0 + wobble) / f64::from(RATE);
        let up = (t / rise).min(1.0);
        let down = ((secs - t) / 0.06).clamp(0.0, 1.0);
        let mut v = 0.0;
        for k in 1..=9 {
            let k = f64::from(k);
            v += (phase * k).sin() * k.powf(-bright);
        }
        v * level * up * up * (3.0 - 2.0 * up) * down
    });
}

fn hit(out: &mut [f32], dice: &mut Dice, at: f64, kind: usize, level: f64) {
    match kind {
        0 => {
            let mut phase = 0.0;
            add(out, at, 0.25, |t| {
                phase +=
                    std::f64::consts::TAU * (48.0 + 110.0 * (-t * 38.0).exp()) / f64::from(RATE);
                phase.sin() * (-t * 14.0).exp() * level * (t / 0.001).min(1.0)
            });
        }
        1 => {
            let mut last = 0.0;
            add(out, at, 0.2, |t| {
                let noise = dice.next() * 2.0 - 1.0;
                last = 0.6 * last + 0.4 * noise;
                (last * 1.3 * (-t * 20.0).exp()
                    + 0.5 * (std::f64::consts::TAU * 190.0 * t).sin() * (-t * 26.0).exp())
                    * level
            });
        }
        _ => {
            let mut last = 0.0;
            add(out, at, 0.06, |t| {
                let noise = dice.next() * 2.0 - 1.0;
                let high = noise - last;
                last = noise;
                high * 0.5 * (-t * 70.0).exp() * level
            });
        }
    }
}

fn perform(take: &Take, seed: u64) -> Made {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let frames = (take.secs * f64::from(RATE)) as usize;
    let mut out = vec![0.0_f32; frames];
    // The true beats.
    let mut beats = Vec::new();
    let split = take.split as f64;
    let first_period = 60.0 / take.bpm;
    let mut t = take.lead + take.pickup as f64 / split * first_period;
    let downbeat = 0;
    let mut drift = 1.0_f64;
    let mut pause = None;
    while t < take.secs - 0.3 {
        beats.push(t);
        let through = t / take.secs;
        let pace = match take.feel {
            Feel::Steady | Feel::Free => 1.0,
            Feel::Jump(to) => {
                if through > 0.5 {
                    to
                } else {
                    1.0
                }
            }
            Feel::Ramp(to) => to.powf(through),
            Feel::Sway(depth, secs) => 1.0 + depth * (std::f64::consts::TAU * t / secs).sin(),
            Feel::Wander(step) => {
                drift = (drift + dice.around(step)).clamp(0.85, 1.18);
                drift
            }
        };
        let mut next = t + first_period / pace;
        if matches!(take.feel, Feel::Free) {
            next = t + first_period * (0.45 + 1.4 * dice.next());
        }
        if take.pause > 0.0 && pause.is_none() && through > 0.5 && beats.len() % 4 == 1 {
            pause = Some((t + 0.3, next + take.pause));
            next += take.pause;
        }
        t = next;
    }
    let position = |beat: f64| -> f64 {
        let i = beat.floor();
        if i < 0.0 {
            return beats[0] + beat * first_period;
        }
        let i = i as usize;
        let from = beats[i.min(beats.len() - 1)];
        let to = beats.get(i + 1).copied().unwrap_or(from + first_period);
        from + (to - from) * beat.fract()
    };
    let resting = |at: f64| pause.is_some_and(|(a, b): (f64, f64)| at > a && at < b - 0.05);
    let chords = [
        [40.0, 47.0, 52.0, 56.0, 59.0, 64.0],
        [45.0, 52.0, 57.0, 61.0, 64.0, 69.0],
        [42.0, 49.0, 54.0, 57.0, 61.0, 66.0],
        [47.0, 54.0, 59.0, 63.0, 66.0, 71.0],
    ];
    let slots = beats.len() * take.split;
    for slot in -(take.pickup as i64)..slots as i64 {
        let beat = slot as f64 / split;
        let within = slot.rem_euclid(take.split as i64) as usize;
        let on_beat = within == 0;
        let in_bar = (slot.div_euclid(take.split as i64)).rem_euclid(take.beats_per_bar as i64);
        let bar = slot.div_euclid((take.split * take.beats_per_bar) as i64);
        let chord = chords[bar.rem_euclid(4) as usize];
        let at = position(beat) + dice.around(take.loose / 1_000.0);
        if resting(position(beat)) || at < 0.0 {
            continue;
        }
        let step = first_period / split;
        let accent = if in_bar == 0 && on_beat {
            1.0
        } else if on_beat {
            0.8
        } else {
            0.55
        } * (0.85 + 0.3 * dice.next());
        match take.player {
            Player::Drums => {
                hit(&mut out, &mut dice, at, 2, 0.35 * accent);
                let backbeat = if take.beats_per_bar == 4 {
                    in_bar % 2 == 1
                } else {
                    in_bar != 0
                };
                if on_beat && backbeat {
                    let at = at + dice.around(take.loose / 2_000.0);
                    hit(&mut out, &mut dice, at, 1, 0.7);
                } else if on_beat || (dice.next() < 0.25 && !on_beat) {
                    hit(&mut out, &mut dice, at, 0, 0.8);
                }
            }
            Player::Strum | Player::Songwriter => {
                // Down on the beat, up between, some left out.
                if !on_beat && dice.next() < 0.25 {
                    continue;
                }
                let spread = 0.004 + 0.003 * dice.next();
                let order: Vec<usize> = if on_beat {
                    (0..6).collect()
                } else {
                    (2..6).rev().collect()
                };
                for (n, s) in order.into_iter().enumerate() {
                    string(
                        &mut out,
                        &mut dice,
                        at + n as f64 * spread,
                        chord[s],
                        0.22 * accent,
                        (step * 1.6).min(0.9),
                    );
                }
                if take.player == Player::Songwriter && on_beat && in_bar % 2 == 0 {
                    let at = at + dice.around(0.045);
                    let note = chord[3 + (dice.next() * 3.0) as usize] + 12.0;
                    held(&mut out, at, note, 0.12, first_period * 1.8, 0.07, 1.3);
                }
            }
            Player::Picked => {
                let s = [0, 3, 1, 4, 2, 5, 3, 4][slot.rem_euclid(8) as usize];
                string(&mut out, &mut dice, at, chord[s], 0.3 * accent, 0.9);
            }
            Player::Piano => {
                if on_beat && in_bar % 2 == 0 {
                    hammer(&mut out, at, chord[0], 0.35 * accent, first_period * 1.9);
                    hammer(&mut out, at, chord[1], 0.25 * accent, first_period * 1.9);
                }
                if dice.next() < if on_beat { 0.9 } else { 0.7 } {
                    let note = chord[2 + (dice.next() * 4.0) as usize] + 12.0;
                    let at = at + dice.around(0.004);
                    hammer(&mut out, at, note, 0.3 * accent, step * 1.8);
                }
            }
            Player::Bowed | Player::Sung => {
                // A line in beats and half beats, each note leaning in.
                if !on_beat && dice.next() < 0.6 {
                    continue;
                }
                let note = chord[2 + (dice.next() * 4.0) as usize] + 5.0;
                let (rise, bright) = if take.player == Player::Bowed {
                    (0.09 + 0.05 * dice.next(), 1.0)
                } else {
                    (0.05 + 0.03 * dice.next(), 1.5)
                };
                // Players start early, so that the note speaks on the beat.
                held(
                    &mut out,
                    at - rise * 0.4,
                    note,
                    0.3,
                    first_period * 0.98,
                    rise,
                    bright,
                );
            }
        }
    }
    let hiss = 0.0006;
    for v in &mut out {
        *v += ((dice.next() * 2.0 - 1.0) * hiss) as f32;
    }
    Made {
        audio: AudioBuffer::new(RATE, vec![out]),
        beats,
        downbeat,
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Score {
    /// Share of true beats with a found one within 70 ms, and the reverse.
    hits: f64,
    clean: f64,
    median: f64,
    p90: f64,
    worst: f64,
    /// Share of found beats called sure, and of those, the ones that are right.
    sure: f64,
    honest: f64,
}

fn compare(truth: &[f64], found: &[Beat], from: f64, to: f64) -> Score {
    let near = |list: &mut dyn Iterator<Item = f64>, at: f64| -> f64 {
        list.map(|b| (b - at).abs()).fold(f64::INFINITY, f64::min)
    };
    let truth: Vec<f64> = truth
        .iter()
        .copied()
        .filter(|t| (from..=to).contains(t))
        .collect();
    let mut misses: Vec<f64> = truth
        .iter()
        .map(|&t| near(&mut found.iter().map(|b| b.secs), t))
        .collect();
    misses.sort_by(f64::total_cmp);
    let inside: Vec<&Beat> = found
        .iter()
        .filter(|b| b.secs > from - 0.1 && b.secs < to + 0.1)
        .collect();
    let right = |b: &&&Beat| near(&mut truth.iter().copied(), b.secs) <= 0.07;
    let sure: Vec<&&Beat> = inside.iter().filter(|b| b.sure >= SURE).collect();
    let count = |n: usize, of: usize| n as f64 / of.max(1) as f64;
    let hit: Vec<f64> = misses.iter().copied().filter(|m| *m <= 0.07).collect();
    Score {
        hits: count(hit.len(), truth.len()),
        clean: count(inside.iter().filter(right).count(), inside.len()),
        median: misses.get(misses.len() / 2).copied().unwrap_or(9.0) * 1e3,
        p90: misses.get(misses.len() * 9 / 10).copied().unwrap_or(9.0) * 1e3,
        worst: misses.last().copied().unwrap_or(9.0) * 1e3,
        sure: count(sure.len(), inside.len()),
        honest: if sure.is_empty() {
            1.0
        } else {
            count(sure.iter().filter(|b| right(b)).count(), sure.len())
        },
    }
}

/// The same beats counted `speed` times as fast, or at half speed for zero.
fn respaced(beats: &[f64], speed: usize) -> Vec<Vec<f64>> {
    if speed > 0 {
        let mut out = Vec::new();
        for pair in beats.windows(2) {
            for k in 0..speed {
                out.push(pair[0] + (pair[1] - pair[0]) * k as f64 / speed as f64);
            }
        }
        out.extend(beats.last());
        vec![out]
    } else {
        (0..2)
            .map(|p| beats.iter().copied().skip(p).step_by(2).collect())
            .collect()
    }
}

/// What the older detector would give: one tempo and its changes.
fn older(audio: &AudioBuffer) -> Vec<Beat> {
    let Some((bpm, phase)) = estimate_tempo_and_phase(audio) else {
        return Vec::new();
    };
    let points = extract_tempo_points(audio, bpm, phase, 4);
    let map = daw_core::TempoMap::new(bpm, &points);
    (0..)
        .map(|k| phase + map.tick_to_seconds(k * 960))
        .take_while(|t| *t < audio.duration_secs())
        .map(|secs| Beat {
            secs,
            sure: 1.0,
            played: true,
        })
        .collect()
}

/// The best reading of the found beats, and the speed it takes.
fn read(truth: &[f64], found: &[Beat]) -> (&'static str, Score) {
    let (Some(&from), Some(&to)) = (truth.first(), truth.last()) else {
        return ("-", Score::default());
    };
    let straight = compare(truth, found, from, to);
    if straight.hits > 0.8 && straight.clean > 0.8 {
        return ("x1", straight);
    }
    let value = |s: &Score| s.hits.min(s.clean);
    let mut best = ("x1", straight);
    for (name, speed) in [("x2", 2), ("x3", 3), ("/2", 0)] {
        for other in respaced(truth, speed) {
            let s = compare(&other, found, from, to);
            if value(&s) > value(&best.1) + 0.15 {
                best = (name, s);
            }
        }
    }
    best
}

fn takes() -> Vec<Take> {
    use Feel::*;
    use Player::*;
    vec![
        Take {
            name: "drums steady",
            ..TAKE
        },
        Take {
            name: "drums ramp 90>125",
            bpm: 90.0,
            feel: Ramp(1.39),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "drums slowing 140>100",
            bpm: 140.0,
            feel: Ramp(0.71),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "drums sway 6%",
            feel: Sway(0.06, 25.0),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "drums loose 18ms",
            loose: 18.0,
            ..TAKE
        },
        Take {
            name: "drums pause 2.6s",
            pause: 2.6,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "drums slow 62 16ths",
            bpm: 62.0,
            split: 4,
            ..TAKE
        },
        Take {
            name: "drums fast 172",
            bpm: 172.0,
            ..TAKE
        },
        Take {
            name: "drums 3/4",
            beats_per_bar: 3,
            bpm: 126.0,
            ..TAKE
        },
        Take {
            name: "drums 6/8 (dotted 66)",
            beats_per_bar: 2,
            split: 3,
            bpm: 66.0,
            ..TAKE
        },
        Take {
            name: "drums 10 s",
            secs: 10.0,
            ..TAKE
        },
        Take {
            name: "strum steady",
            player: Strum,
            ..TAKE
        },
        Take {
            name: "strum wander",
            player: Strum,
            feel: Wander(0.012),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "strum ramp 84>104",
            player: Strum,
            bpm: 84.0,
            feel: Ramp(1.24),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "strum loose 20ms",
            player: Strum,
            loose: 20.0,
            ..TAKE
        },
        Take {
            name: "strum 3/4",
            player: Strum,
            beats_per_bar: 3,
            bpm: 132.0,
            ..TAKE
        },
        Take {
            name: "strum 6/8 (dotted 58)",
            player: Strum,
            beats_per_bar: 2,
            split: 3,
            bpm: 58.0,
            ..TAKE
        },
        Take {
            name: "strum silence 3.2s",
            player: Strum,
            lead: 3.2,
            ..TAKE
        },
        Take {
            name: "strum pickup 1 eighth",
            player: Strum,
            pickup: 1,
            ..TAKE
        },
        Take {
            name: "strum pause 2.6s",
            player: Strum,
            pause: 2.6,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "picked steady",
            player: Picked,
            bpm: 92.0,
            ..TAKE
        },
        Take {
            name: "picked wander",
            player: Picked,
            bpm: 76.0,
            feel: Wander(0.012),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "piano steady",
            player: Piano,
            bpm: 88.0,
            ..TAKE
        },
        Take {
            name: "piano sway 8%",
            player: Piano,
            bpm: 80.0,
            feel: Sway(0.08, 18.0),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "piano loose 22ms",
            player: Piano,
            bpm: 72.0,
            loose: 22.0,
            ..TAKE
        },
        Take {
            name: "piano 10 s",
            player: Piano,
            bpm: 104.0,
            secs: 10.0,
            ..TAKE
        },
        Take {
            name: "bowed steady",
            player: Bowed,
            bpm: 84.0,
            ..TAKE
        },
        Take {
            name: "bowed sway 5%",
            player: Bowed,
            bpm: 84.0,
            feel: Sway(0.05, 20.0),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "sung steady",
            player: Sung,
            bpm: 96.0,
            loose: 18.0,
            ..TAKE
        },
        Take {
            name: "sung wander",
            player: Sung,
            bpm: 90.0,
            loose: 18.0,
            feel: Wander(0.012),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "strum jump 104>80",
            player: Strum,
            bpm: 104.0,
            feel: Jump(0.77),
            secs: 50.0,
            ..TAKE
        },
        Take {
            name: "strum 80>130",
            player: Strum,
            bpm: 80.0,
            feel: Ramp(1.62),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "piano rubato 14%/8s",
            player: Piano,
            bpm: 80.0,
            feel: Sway(0.14, 8.0),
            secs: 60.0,
            ..TAKE
        },
        Take {
            name: "piano pause 4s",
            player: Piano,
            bpm: 90.0,
            pause: 4.0,
            secs: 50.0,
            ..TAKE
        },
        Take {
            name: "strum 6 s",
            player: Strum,
            secs: 6.0,
            ..TAKE
        },
        Take {
            name: "free strum",
            player: Strum,
            feel: Free,
            split: 1,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "free piano",
            player: Piano,
            feel: Free,
            split: 1,
            bpm: 80.0,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "free sung",
            player: Sung,
            feel: Free,
            split: 1,
            bpm: 80.0,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "free picked eighths",
            player: Picked,
            feel: Free,
            split: 2,
            secs: 40.0,
            ..TAKE
        },
        Take {
            name: "songwriter wander",
            player: Songwriter,
            bpm: 94.0,
            loose: 14.0,
            feel: Wander(0.01),
            secs: 90.0,
            ..TAKE
        },
        Take {
            name: "songwriter whole song",
            player: Songwriter,
            bpm: 112.0,
            loose: 14.0,
            feel: Wander(0.008),
            secs: 215.0,
            ..TAKE
        },
    ]
}

fn line(name: &str, level: &str, s: &Score) -> String {
    format!(
        "{name:<26} {level:<3} hits {:>4.0}% clean {:>4.0}%  median {:>5.1}  p90 {:>6.1}  worst {:>6.0} ms  sure {:>4.0}% of which right {:>4.0}%",
        s.hits * 100.0,
        s.clean * 100.0,
        s.median,
        s.p90,
        s.worst,
        s.sure * 100.0,
        s.honest * 100.0
    )
}

#[test]
#[ignore = "prints the full table"]
fn accuracy_table() {
    let cancel = AtomicBool::new(false);
    let filter = std::env::var("ONLY").unwrap_or_default();
    let takes = takes();
    let rows: Vec<String> = std::thread::scope(|scope| {
        let jobs: Vec<_> = takes
            .iter()
            .filter(|t| t.name.contains(&filter))
            .map(|take| {
                let cancel = &cancel;
                scope.spawn(move || {
                    let mut out = String::new();
                    for seed in 1..=3 {
                        let made = perform(take, seed);
                        let finder = BeatFinder::listen(&made.audio, cancel).unwrap();
                        let found = finder
                            .track(&Search {
                                thirds: take.split == 3,
                                ..Search::default()
                            })
                            .unwrap_or_default();
                        let (level, s) = read(&made.beats, &found);
                        out += &line(take.name, level, &s);
                        let down = finder.downbeat(&found, take.beats_per_bar);
                        let near = found
                            .iter()
                            .position(|b| (b.secs - made.beats[made.downbeat]).abs() < 0.1)
                            .map_or(99, |i| i % take.beats_per_bar);
                        if level == "x1" {
                            out += &format!(
                                "  bar {} {:.2}",
                                if down.first == near { "ok " } else { "off" },
                                down.sure
                            );
                        }
                        let (level, s) = read(&made.beats, &older(&made.audio));
                        out += &format!(
                            "  | older {level} {:>3.0}% {:>5.0}ms\n",
                            s.hits * 100.0,
                            s.p90
                        );
                    }
                    out
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    });
    print!("{}", rows.concat());
}

#[test]
#[ignore = "needs a folder of recordings"]
fn recorded_drumming() {
    let folder = std::path::PathBuf::from(std::env::var_os("OVERDAW_BEATS").unwrap());
    let list = std::fs::read_to_string(folder.join("list.csv")).unwrap();
    let cancel = AtomicBool::new(false);
    let rows: Vec<String> = std::thread::scope(|scope| {
        let jobs: Vec<_> = list
            .lines()
            .map(|row| {
                let (folder, cancel) = (&folder, &cancel);
                scope.spawn(move || {
                    let mut cells = row.split(',');
                    let file = cells.next().unwrap();
                    let bpm: f64 = cells.next().unwrap().parse().unwrap();
                    let meter = cells.next().unwrap();
                    let style = cells.next().unwrap();
                    // When the recording lags its click, and what it spans.
                    let mut number = |i| cells.nth(i).and_then(|v| v.parse::<f64>().ok());
                    let late = number(2).unwrap_or(0.0);
                    let (from, to) = (number(0).unwrap_or(0.0), number(0).unwrap_or(9e9));
                    let audio = daw_transcribe::decode_local_file(&folder.join(file)).unwrap();
                    let mut out = String::new();
                    // As played, then with the tape speed swaying so the
                    // tempo drifts by a known amount.
                    for depth in [0.0, 0.06] {
                        let (audio, warp) = sway(&audio, depth);
                        let secs = audio.duration_secs();
                        let beat = 60.0 / bpm;
                        let truth: Vec<f64> = (0..)
                            .map(|k| f64::from(k) * beat)
                            .filter(|t| *t >= from - 0.1)
                            .take_while(|t| *t <= to + 0.1)
                            .map(|t| warp(t + late))
                            .take_while(|t| *t < secs - 0.2)
                            .collect();
                        let finder = BeatFinder::listen(&audio, cancel).unwrap();
                        let found = finder
                            .track(&Search {
                                thirds: meter == "6-8",
                                ..Search::default()
                            })
                            .unwrap_or_default();
                        let (level, s) = read(&truth, &found);
                        out += &line(&format!("{file} {bpm} {meter} {style}"), level, &s);
                        let (level, s) = read(&truth, &older(&audio));
                        out += &format!(
                            "  | older {level} {:>3.0}% {:>5.0}ms\n",
                            s.hits * 100.0,
                            s.p90
                        );
                    }
                    out
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    });
    print!("{}", rows.concat());
}

/// Plays a recording at a speed that sways, and tells where each moment went.
fn sway(audio: &AudioBuffer, depth: f64) -> (AudioBuffer, impl Fn(f64) -> f64 + use<>) {
    let rate = f64::from(audio.sample_rate);
    const TURN: f64 = 30.0;
    // Where the source moment `s` lands.
    let warp = move |s: f64| {
        let w = std::f64::consts::TAU / TURN;
        s + depth / w * (1.0 - (w * s).cos())
    };
    if depth == 0.0 {
        return (audio.clone(), warp);
    }
    let mono = audio.mono();
    let count = (warp(mono.len() as f64 / rate) * rate) as usize;
    let mut out = Vec::with_capacity(count);
    let mut s = 0.0;
    for i in 0..count {
        let t = i as f64 / rate;
        for _ in 0..3 {
            let w = std::f64::consts::TAU / TURN;
            s -= (warp(s) - t) / (1.0 + depth * (w * s).sin());
        }
        let at = (s * rate).max(0.0);
        let k = at as usize;
        let f = (at - k as f64) as f32;
        let v = |i: usize| mono.get(i).copied().unwrap_or(0.0);
        out.push(v(k) * (1.0 - f) + v(k + 1) * f);
    }
    (AudioBuffer::new(audio.sample_rate, vec![out]), warp)
}

/// The takes a session could hold, short enough to check every time.
#[test]
fn follows_a_performance_without_a_click() {
    let cancel = AtomicBool::new(false);
    let short = |name: &str| {
        let mut take = takes().into_iter().find(|t| t.name == name).unwrap();
        take.secs = take.secs.min(20.0);
        take
    };
    std::thread::scope(|scope| {
        for name in [
            "drums ramp 90>125",
            "strum wander",
            "strum silence 3.2s",
            "piano rubato 14%/8s",
            "bowed steady",
            "strum 6/8 (dotted 58)",
        ] {
            let (take, cancel) = (short(name), &cancel);
            scope.spawn(move || {
                let made = perform(&take, 1);
                let finder = BeatFinder::listen(&made.audio, cancel).unwrap();
                let search = Search {
                    thirds: take.split == 3,
                    ..Search::default()
                };
                let found = finder.track(&search).unwrap();
                let (level, score) = read(&made.beats, &found);
                println!("{}", line(name, level, &score));
                assert_eq!(level, "x1", "{name}");
                assert!(
                    score.hits >= 0.95 && score.clean >= 0.95,
                    "{name}: {score:?}"
                );
                assert!(
                    score.median <= 20.0 && score.p90 <= 45.0,
                    "{name}: {score:?}"
                );
                assert!(score.sure >= 0.7, "{name} should be trusted: {score:?}");
            });
        }
    });
}

#[test]
fn says_when_there_is_no_beat() {
    let cancel = AtomicBool::new(false);
    for name in ["free strum", "free sung"] {
        let mut take = takes().into_iter().find(|t| t.name == name).unwrap();
        take.secs = 20.0;
        let made = perform(&take, 2);
        let finder = BeatFinder::listen(&made.audio, &cancel).unwrap();
        let found = finder.track(&Search::default()).unwrap_or_default();
        let sure = found.iter().filter(|b| b.sure >= SURE).count();
        assert!(sure * 4 <= found.len(), "{name}: {sure} of {}", found.len());
    }
}

#[test]
fn a_stop_in_the_middle_is_doubted_and_the_beat_found_again() {
    let mut take = takes()
        .into_iter()
        .find(|t| t.name == "strum pause 2.6s")
        .unwrap();
    take.secs = 24.0;
    let made = perform(&take, 1);
    let (stop, go) = made
        .beats
        .windows(2)
        .map(|b| (b[0], b[1]))
        .find(|(a, b)| b - a > 2.0)
        .unwrap();
    let finder = BeatFinder::listen(&made.audio, &AtomicBool::new(false)).unwrap();
    let found = finder.track(&Search::default()).unwrap();
    for beat in &found {
        if beat.secs > stop + 0.8 && beat.secs < go - 0.3 {
            assert!(beat.sure < SURE, "{beat:?} is in the rest");
        }
    }
    let after = compare(&made.beats, &found, go, take.secs - 0.5);
    assert!(after.hits >= 0.95, "{after:?}");
}

#[test]
fn a_speed_and_corrected_beats_steer_the_search() {
    let take = Take {
        player: Player::Strum,
        secs: 16.0,
        ..TAKE
    };
    let made = perform(&take, 1);
    let finder = BeatFinder::listen(&made.audio, &AtomicBool::new(false)).unwrap();
    let rate = |beats: &[Beat]| {
        60.0 * (beats.len() - 1) as f64 / (beats.last().unwrap().secs - beats[0].secs)
    };
    let double = finder
        .track(&Search {
            near_bpm: Some(200.0),
            ..Search::default()
        })
        .unwrap();
    assert!((rate(&double) - 200.0).abs() < 6.0, "{}", rate(&double));
    // Beats fixed between the played ones pull the rest over with them.
    let fixed: Vec<f64> = (3..20)
        .map(|i| (made.beats[i] + made.beats[i + 1]) / 2.0)
        .collect();
    let moved = finder
        .track(&Search {
            near_bpm: Some(100.0),
            fixed: fixed.clone(),
            ..Search::default()
        })
        .unwrap();
    for secs in fixed {
        assert!(moved.iter().any(|b| b.secs == secs && b.sure == 1.0));
    }
}

#[test]
fn quiet_wide_and_short_recordings() {
    let cancel = AtomicBool::new(false);
    let made = perform(&Take { secs: 12.0, ..TAKE }, 1);
    let mono = &made.audio.channels[0];
    let count = |channels: Vec<Vec<f32>>| {
        BeatFinder::listen(&AudioBuffer::new(RATE, channels), &cancel)
            .unwrap()
            .track(&Search::default())
            .map_or(0, |b| b.len())
    };
    let plain = count(vec![mono.clone()]);
    let quiet: Vec<f32> = mono.iter().map(|v| v * 0.004).collect();
    assert_eq!(count(vec![quiet]), plain);
    // Sides that cancel each other out in mono.
    let flipped: Vec<f32> = mono.iter().map(|v| -v).collect();
    assert_eq!(count(vec![mono.clone(), flipped]), plain);
    let listen =
        |samples: Vec<f32>| BeatFinder::listen(&AudioBuffer::new(RATE, vec![samples]), &cancel);
    assert!(listen(vec![0.0; RATE as usize * 8]).is_err());
    assert!(listen(mono[..RATE as usize * 2].to_vec()).is_err());
    assert!(listen(Vec::new()).is_err());
    let stop = AtomicBool::new(true);
    assert!(BeatFinder::listen(&made.audio, &stop).is_err());
}
