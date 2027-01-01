//! Musical coordinate, pitch, duration, and step-sequencer notation parsers.

use daw_core::steps::{Hit, PITCHES, Pattern, TICKS};
use daw_core::{PPQ, SignatureMap};
use daw_plugins::{PAD_COUNT, RACK_BASE_KEY};
use serde_json::Value;

/// Formats `tick` as 1-based `bar.beat.sixteenth` (with optional `+Nt` remainder),
/// matching [`parse_position`].
#[must_use]
pub fn format_bar_beat_sixteenth(tick: u64, meter: &SignatureMap) -> String {
    let pos = meter.position(tick);
    let sixteenth_idx = u64::from(pos.tick) / TICKS + 1;
    let rem = u64::from(pos.tick) % TICKS;
    if rem == 0 {
        format!("{}.{}.{}", pos.bar, pos.beat, sixteenth_idx)
    } else {
        format!("{}.{}.{}+{}t", pos.bar, pos.beat, sixteenth_idx, rem)
    }
}

/// Formats a MIDI note number (`0..=127`) using OverDAW's octave convention (`C4 = 60`, `C2 = 36`).
#[must_use]
pub fn format_pitch(pitch: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let octave = i32::from(pitch / 12) - 1;
    let name = NAMES[usize::from(pitch % 12)];
    format!("{name}{octave}")
}

/// Parses a MIDI pitch from an integer (`0..=127`), numeric string, or note name (`C4`, `F#2`, `Bb3`, `C-1`).
pub fn parse_pitch(value: &Value) -> Result<u8, String> {
    if let Some(num) = value.as_u64() {
        return u8::try_from(num)
            .ok()
            .filter(|&p| p <= 127)
            .ok_or_else(|| format!("MIDI pitch {num} is out of range 0..=127"));
    }
    let Some(raw) = value.as_str() else {
        return Err(
            "pitch must be a MIDI note number (0..127) or note name like \"C4\"".to_owned(),
        );
    };
    let s = raw.trim();
    if let Ok(num) = s.parse::<u8>() {
        if num <= 127 {
            return Ok(num);
        }
        return Err(format!("MIDI pitch {num} is out of range 0..=127"));
    }
    let mut chars = s.chars();
    let letter = chars
        .next()
        .ok_or_else(|| "empty pitch string".to_owned())?
        .to_ascii_uppercase();
    let base_pc: i32 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return Err(format!("invalid pitch name: {raw:?}")),
    };
    let mut rest = chars.as_str().trim();
    let mut accidental = 0_i32;
    if let Some(after) = rest
        .strip_prefix("##")
        .or_else(|| rest.strip_prefix("♯♯"))
        .or_else(|| rest.strip_prefix('𝄪'))
    {
        accidental = 2;
        rest = after;
    } else if let Some(after) = rest
        .strip_prefix("bb")
        .or_else(|| rest.strip_prefix("♭♭"))
        .or_else(|| rest.strip_prefix('𝄫'))
    {
        accidental = -2;
        rest = after;
    } else if let Some(after) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
        accidental = 1;
        rest = after;
    } else if let Some(after) = rest
        .strip_prefix('b')
        .or_else(|| rest.strip_prefix('B'))
        .or_else(|| rest.strip_prefix('♭'))
    {
        accidental = -1;
        rest = after;
    }
    let octave: i32 = rest
        .trim()
        .parse()
        .map_err(|_| format!("invalid octave in pitch {raw:?}"))?;
    let midi = (i64::from(octave) + 1) * 12 + i64::from(base_pc + accidental);
    u8::try_from(midi)
        .ok()
        .filter(|&p| p <= 127)
        .ok_or_else(|| format!("pitch {raw:?} (MIDI {midi}) is outside 0..=127"))
}

fn checked_bar(meter: &SignatureMap, bar: u64, tick: u64) -> Result<u64, String> {
    if tick >= meter.bar_tick(bar) {
        return Err(format!("Position falls outside bar {bar}"));
    }
    Ok(tick)
}
/// Parses a timeline or clip-local position into PPQ ticks (`PPQ = 960`).
///
/// Accepted forms:
/// - Number: beats from 0 (`0`, `1.5`, `4.0`)
/// - Object: `{ "ticks": u64 }` or `{ "bar": 1.., "beat": 1.., "sixteenth": 1.. }` / `{ "tick": 0.. }`
/// - String:
///   - `"960t"` / `"960 ticks"` -> raw ticks
///   - `"1.1.1"` or `"1.1.2+7t"` (1-based `bar.beat.sixteenth` plus optional ticks)
///   - `"01:1:000"` (`bar:beat:tick`, 1-based bar/beat, 0-based tick)
///   - `"4 bars"` / `"2 beats"`
pub fn parse_position(value: &Value, meter: &SignatureMap) -> Result<u64, String> {
    if let Some(beats) = value.as_f64() {
        return beats_to_ticks(beats, meter);
    }
    if let Some(obj) = value.as_object() {
        if obj.is_empty() {
            return Err(
                "A position needs ticks or a musical coordinate (e.g. {\"bar\": 1})".into(),
            );
        }
        let field = |name: &str| {
            obj.get(name)
                .map(|v| {
                    v.as_u64()
                        .ok_or_else(|| format!("Position {name} must be a nonnegative integer"))
                })
                .transpose()
        };
        if let Some(ticks) = field("ticks")? {
            if obj.len() != 1 {
                return Err(
                    "Use ticks alone, or use a bar/beat position; do not mix coordinates".into(),
                );
            }
            return Ok(ticks);
        }
        if let Some(key) = obj
            .keys()
            .find(|k| !matches!(k.as_str(), "bar" | "beat" | "sixteenth" | "tick"))
        {
            return Err(format!(
                "Unknown position field {key}. Use ticks or bar/beat/sixteenth/tick."
            ));
        }
        let bar = field("bar")?.unwrap_or(1);
        let beat = field("beat")?.unwrap_or(1);
        if bar == 0 || beat == 0 {
            return Err("bar and beat in position objects are 1-based".to_owned());
        }
        let bar_start = meter.bar_tick(bar - 1);
        let sig = meter.at(bar_start);
        let mut tick = bar_start.saturating_add((beat - 1).saturating_mul(sig.ticks_per_beat()));
        if let Some(sub) = field("sixteenth")? {
            if sub == 0 {
                return Err("sixteenth in position objects is 1-based".to_owned());
            }
            tick = tick.saturating_add((sub - 1).saturating_mul(TICKS));
        }
        if let Some(sub_tick) = field("tick")? {
            tick = tick.saturating_add(sub_tick);
        }
        return checked_bar(meter, bar, tick);
    }
    let Some(raw) = value.as_str() else {
        return Err("position must be beats (number), \"bar.beat.sixteenth\", \"bar:beat:tick\", \"N bars\", or {\"ticks\": N}".to_owned());
    };
    parse_position_str(raw, meter)
}

fn parse_position_str(raw: &str, meter: &SignatureMap) -> Result<u64, String> {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(num_str) = lower
        .strip_suffix("ticks")
        .or_else(|| lower.strip_suffix("tick"))
        .or_else(|| lower.strip_suffix('t'))
        && let Ok(ticks) = num_str.trim().parse::<u64>()
    {
        return Ok(ticks);
    }
    if let Some(num_str) = lower
        .strip_suffix("bars")
        .or_else(|| lower.strip_suffix("bar"))
        && let Ok(bars) = num_str.trim().parse::<f64>()
    {
        return bars_to_ticks(bars, meter);
    }
    if let Some(num_str) = lower
        .strip_suffix("beats")
        .or_else(|| lower.strip_suffix("beat"))
        && let Ok(beats) = num_str.trim().parse::<f64>()
    {
        return beats_to_ticks(beats, meter);
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() == 3 {
            let bar: u64 = parts[0]
                .trim()
                .parse()
                .map_err(|_| format!("invalid bar in {raw:?}"))?;
            let beat: u64 = parts[1]
                .trim()
                .parse()
                .map_err(|_| format!("invalid beat in {raw:?}"))?;
            let sub_tick: u64 = parts[2]
                .trim()
                .parse()
                .map_err(|_| format!("invalid sub-tick in {raw:?}"))?;
            if bar == 0 || beat == 0 {
                return Err(format!("bar and beat are 1-based in {raw:?}"));
            }
            let bar_start = meter.bar_tick(bar - 1);
            let sig = meter.at(bar_start);
            return checked_bar(
                meter,
                bar,
                bar_start
                    .saturating_add((beat - 1).saturating_mul(sig.ticks_per_beat()))
                    .saturating_add(sub_tick),
            );
        }
    }
    if s.contains('.') && s.parse::<f64>().is_err() {
        let parts: Vec<&str> = lower.split('.').collect();
        if (2..=3).contains(&parts.len()) {
            let sub = parts.get(2).copied().unwrap_or("1");
            let (sixteenth, remainder) = if let Some((pos, suffix)) = sub.split_once('+') {
                let ticks = suffix
                    .strip_suffix('t')
                    .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|digits| digits.parse::<u64>().ok())
                    .filter(|&ticks| ticks < TICKS)
                    .ok_or_else(|| format!("invalid tick remainder in {raw:?}. Use +0t through +239t after the sixteenth. For 320 ticks after 1.3.1 use 1.3.2+80t"))?;
                (pos, ticks)
            } else {
                (sub, 0)
            };
            let bar: u64 = parts[0]
                .trim()
                .parse()
                .map_err(|_| format!("invalid bar in {raw:?}"))?;
            let beat: u64 = parts[1]
                .trim()
                .parse()
                .map_err(|_| format!("invalid beat in {raw:?}"))?;
            let sixteenth: u64 = sixteenth
                .trim()
                .parse()
                .map_err(|_| format!("invalid sixteenth in {raw:?}"))?;
            if bar == 0 || beat == 0 || sixteenth == 0 {
                return Err(format!("bar.beat.sixteenth values are 1-based in {raw:?}"));
            }
            let bar_start = meter.bar_tick(bar - 1);
            let sig = meter.at(bar_start);
            return checked_bar(
                meter,
                bar,
                bar_start
                    .saturating_add((beat - 1).saturating_mul(sig.ticks_per_beat()))
                    .saturating_add((sixteenth - 1).saturating_mul(TICKS))
                    .saturating_add(remainder),
            );
        }
    }
    if let Ok(beats) = s.parse::<f64>() {
        return beats_to_ticks(beats, meter);
    }
    Err(format!("unrecognized musical position: {raw:?}"))
}

/// Parses a duration into non-zero PPQ ticks.
///
/// Accepted forms:
/// - Number: beats (`0.25`, `1.0`, `4.0`)
/// - Object: `{ "ticks": u64 }`
/// - String: `"1/4"`, `"1/8"`, `"1/16"`, `"1/32"`, `"1/8t"`, `"1/16t"`, `"1/4."`, `"1 bar"`, `"4 bars"`, `"2 beats"`, `"480t"`
pub fn parse_duration(value: &Value, meter: &SignatureMap, at_tick: u64) -> Result<u64, String> {
    parse_edge_duration(value, meter, at_tick, false)
}

/// Measure a duration back from an exclusive right edge. Thus a one-bar fade
/// ending on a downbeat covers the preceding bar, even across a meter change.
pub(crate) fn parse_duration_ending_at(
    value: &Value,
    meter: &SignatureMap,
    end_tick: u64,
) -> Result<u64, String> {
    parse_edge_duration(value, meter, end_tick, true)
}

fn parse_edge_duration(
    value: &Value,
    meter: &SignatureMap,
    at_tick: u64,
    from_end: bool,
) -> Result<u64, String> {
    let inside = if from_end {
        at_tick.saturating_sub(1)
    } else {
        at_tick
    };
    let beat_duration = |beats| duration_beats_to_ticks(beats, meter.at(inside).ticks_per_beat());
    if let Some(beats) = value.as_f64() {
        return beat_duration(beats);
    }
    if let Some(obj) = value.as_object()
        && let Some(ticks) = obj.get("ticks").and_then(Value::as_u64)
    {
        return Ok(ticks.max(1));
    }
    let Some(raw) = value.as_str() else {
        return Err(
            "duration must be beats (number), note value like \"1/8\"/\"1/16\", \"N bars\", or {\"ticks\": N}"
                .to_owned(),
        );
    };
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(num_str) = lower
        .strip_suffix("ticks")
        .or_else(|| lower.strip_suffix("tick"))
        .or_else(|| lower.strip_suffix('t'))
        && let Ok(ticks) = num_str.trim().parse::<u64>()
    {
        return Ok(ticks.max(1));
    }
    if let Some(num_str) = lower
        .strip_suffix("bars")
        .or_else(|| lower.strip_suffix("bar"))
        && let Ok(bars) = num_str.trim().parse::<f64>()
    {
        if !bars.is_finite() || bars <= 0.0 {
            return Err(format!("bar duration must be positive, got {raw:?}"));
        }
        // Measure span on the same fractional bar ruler as musical positions.
        let here = meter.bars_at(at_tick);
        let other = if from_end { here - bars } else { here + bars };
        if other < 0.0 {
            return Err("Bar duration extends before the start of the song".into());
        }
        let boundary = bars_to_ticks(other, meter)?;
        return Ok(at_tick.abs_diff(boundary).max(1));
    }
    if let Some(num_str) = lower
        .strip_suffix("beats")
        .or_else(|| lower.strip_suffix("beat"))
        && let Ok(beats) = num_str.trim().parse::<f64>()
    {
        return beat_duration(beats);
    }
    let (dotted, triplet, core) = if let Some(c) = lower.strip_suffix('.') {
        (true, false, c.trim())
    } else if let Some(c) = lower.strip_suffix('t') {
        (false, true, c.trim())
    } else {
        (false, false, lower.as_str())
    };
    if let Some((num_s, den_s)) = core.split_once('/') {
        let num: f64 = num_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid fraction in duration {raw:?}"))?;
        let den: f64 = den_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid denominator in duration {raw:?}"))?;
        if num <= 0.0 || den <= 0.0 {
            return Err(format!("duration must be positive, got {raw:?}"));
        }
        let mut ticks = (f64::from(PPQ) * 4.0) * (num / den);
        if dotted {
            ticks *= 1.5;
        } else if triplet {
            ticks *= 2.0 / 3.0;
        }
        return Ok((ticks.round() as u64).max(1));
    }
    if let Ok(beats) = s.parse::<f64>() {
        return beat_duration(beats);
    }
    Err(format!("unrecognized duration: {raw:?}"))
}

fn beats_to_ticks(beats: f64, meter: &SignatureMap) -> Result<u64, String> {
    if !beats.is_finite() || beats < 0.0 {
        return Err(format!(
            "beat position must be finite and >= 0, got {beats}"
        ));
    }
    let whole = beats.floor() as u64;
    let frac = beats - whole as f64;
    let base = meter.beat_tick(whole);
    if frac == 0.0 {
        return Ok(base);
    }
    // The ruler counts the shortened beat before an off-grid meter change
    // as one beat. Interpolate between the same boundaries as whole beat
    // positions, or a pickup at 5.75 beats can land *after* beat 6.
    let width = meter
        .beat_tick(whole.saturating_add(1))
        .saturating_sub(base);
    Ok(base.saturating_add((frac * width as f64).round() as u64))
}

fn bars_to_ticks(bars: f64, meter: &SignatureMap) -> Result<u64, String> {
    if !bars.is_finite() || bars < 0.0 {
        return Err(format!("bar count must be finite and >= 0, got {bars}"));
    }
    let whole = bars.floor() as u64;
    let frac = bars - whole as f64;
    let base = meter.bar_tick(whole);
    let bar_ticks = meter.bar_tick(whole.saturating_add(1)).saturating_sub(base);
    Ok(base.saturating_add((frac * bar_ticks as f64).round() as u64))
}

fn duration_beats_to_ticks(beats: f64, ticks_per_beat: u64) -> Result<u64, String> {
    if !beats.is_finite() || beats <= 0.0 {
        return Err(format!("duration in beats must be > 0, got {beats}"));
    }
    Ok(((beats * ticks_per_beat as f64).round() as u64).max(1))
}

/// Canonical display name for one of the 16 step-sequencer drum lanes.
#[must_use]
pub fn drum_lane_name(lane: usize) -> &'static str {
    match lane {
        0 => "kick",
        1 => "snare",
        2 => "closed_hat",
        3 => "open_hat",
        4 => "clap",
        5 => "rim",
        6 => "tom_low",
        7 => "crash",
        8 => "ride",
        9 => "floor_tom_low",
        10 => "floor_tom_high",
        11 => "low_mid_tom",
        12 => "hi_mid_tom",
        13 => "high_tom",
        14 => "snare_2",
        15 => "pedal_hat",
        _ => "unknown",
    }
}

/// Resolves a drum lane index (`0..16`), MIDI pitch in `daw_core::steps::PITCHES`, or human alias.
pub fn resolve_drum_lane(value: &Value) -> Result<u8, String> {
    if let Some(idx) = value.as_u64() {
        if idx < 16 {
            return Ok(idx as u8);
        }
        if let Ok(pitch) = u8::try_from(idx)
            && let Some(pos) = PITCHES.iter().position(|&p| p == pitch)
        {
            return Ok(pos as u8);
        }
        return Err(format!(
            "drum lane index/pitch {idx} is not in step lanes 0..15 or GM pitches {PITCHES:?}"
        ));
    }
    let Some(raw) = value.as_str() else {
        return Err(
            "drum lane must be index (0..15), GM pitch (36..51), or name like \"kick\"".to_owned(),
        );
    };
    let norm = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    if let Ok(num) = norm.parse::<u64>() {
        return resolve_drum_lane(&Value::from(num));
    }
    let lane = match norm.as_str() {
        "kick" | "bd" | "bass_drum" | "bassdrum" | "kick_drum" => 0,
        "snare" | "sd" | "snare_drum" | "snare1" => 1,
        "closed_hat" | "ch" | "hh" | "hihat" | "hi_hat" | "closed_hihat" | "hat" => 2,
        "open_hat" | "oh" | "open_hihat" => 3,
        "clap" | "cp" | "handclap" | "hand_clap" => 4,
        "rim" | "rs" | "rimshot" | "side_stick" | "sidestick" => 5,
        "tom_low" | "low_tom" | "lt" | "tom1" => 6,
        "crash" | "cr" | "crash_cymbal" => 7,
        "ride" | "rd" | "ride_cymbal" => 8,
        "floor_tom_low" | "tom_floor_low" | "low_floor_tom" => 9,
        "floor_tom_high" | "tom_floor_high" | "high_floor_tom" => 10,
        "low_mid_tom" | "tom_mid_low" | "tom_mid" | "mid_tom" => 11,
        "hi_mid_tom" | "high_mid_tom" => 12,
        "high_tom" | "tom_high" | "ht" => 13,
        "snare_2" | "snare2" | "electric_snare" | "alt_snare" => 14,
        "pedal_hat" | "ph" | "pedal_hihat" => 15,
        _ => {
            if let Ok(pitch) = parse_pitch(&Value::String(raw.to_owned()))
                && let Some(pos) = PITCHES.iter().position(|&p| p == pitch)
            {
                return Ok(pos as u8);
            }
            return Err(format!("unknown drum lane {raw:?}"));
        }
    };
    Ok(lane)
}

/// Resolves a `DrumRack` pad index (`0..15`), MIDI pitch (`36..=51`), or GM drum
/// alias (`"kick"`, `"snare"`, `"closed_hat"`, etc.) to a pad index `0..15`.
///
/// Drum aliases follow `daw_core::steps::PITCHES` so `"snare"` maps to pad `2`
/// (MIDI 38) and matches `upsert_drum_pattern`.
pub fn resolve_drum_rack_pad(value: &Value) -> Result<usize, String> {
    if let Some(num) = value.as_u64() {
        if (num as usize) < PAD_COUNT {
            return Ok(num as usize);
        }
        if let Ok(pitch) = u8::try_from(num)
            && (RACK_BASE_KEY..RACK_BASE_KEY + PAD_COUNT as u8).contains(&pitch)
        {
            return Ok(usize::from(pitch - RACK_BASE_KEY));
        }
        return Err(format!(
            "drum rack pad {num} must be pad index 0..{} or MIDI key {}..{}",
            PAD_COUNT - 1,
            RACK_BASE_KEY,
            RACK_BASE_KEY + PAD_COUNT as u8 - 1
        ));
    }
    if let Some(raw) = value.as_str() {
        let trimmed = raw.trim();
        if let Ok(num) = trimmed.parse::<u64>() {
            return resolve_drum_rack_pad(&Value::from(num));
        }
        if let Ok(lane) = resolve_drum_lane(value) {
            let pitch = PITCHES[usize::from(lane)];
            if (RACK_BASE_KEY..RACK_BASE_KEY + PAD_COUNT as u8).contains(&pitch) {
                return Ok(usize::from(pitch - RACK_BASE_KEY));
            }
        }
        if let Ok(pitch) = parse_pitch(value)
            && (RACK_BASE_KEY..RACK_BASE_KEY + PAD_COUNT as u8).contains(&pitch)
        {
            return Ok(usize::from(pitch - RACK_BASE_KEY));
        }
    }
    Err(format!(
        "drum rack pad must be pad index 0..{}, MIDI note 36..51, or drum alias like \"kick\"/\"snare\"/\"closed_hat\"",
        PAD_COUNT - 1
    ))
}

/// Parses a compact ASCII step-grid string into `(step_index, Hit)` entries.
///
/// Whitespace and `|` barlines are ignored. Characters:
/// - `.` / `-` / `_` : rest
/// - `x` : normal hit (`default_velocity`)
/// - `X` / `!` : accented hit (`accent: true`)
/// - `o` : soft/ghost hit (`(default_velocity / 2).max(24)`)
/// - `2` / `3` / `4` : ratchet repeats (`repeats: 2..=4`)
pub fn parse_step_grid(
    grid: &str,
    pattern_length: u8,
    default_velocity: u8,
) -> Result<Vec<(u8, Hit)>, String> {
    let default_velocity = default_velocity.clamp(1, 127);
    let ghost_velocity = (default_velocity / 2).clamp(20, 127);
    let mut hits = Vec::new();
    let mut step = 0_usize;
    for ch in grid.chars() {
        if ch.is_whitespace() || ch == '|' {
            continue;
        }
        if step >= usize::from(pattern_length) {
            return Err(format!(
                "step grid has more than {pattern_length} steps (got extra '{ch}')"
            ));
        }
        let hit = match ch {
            '.' | '-' | '_' => None,
            'x' => Some(Hit {
                velocity: default_velocity,
                chance: 100,
                repeats: 1,
                accent: false,
                nudge: 0,
            }),
            'X' | '!' => Some(Hit {
                velocity: default_velocity,
                chance: 100,
                repeats: 1,
                accent: true,
                nudge: 0,
            }),
            'o' | 'g' => Some(Hit {
                velocity: ghost_velocity,
                chance: 100,
                repeats: 1,
                accent: false,
                nudge: 0,
            }),
            '2' | '3' | '4' => Some(Hit {
                velocity: default_velocity,
                chance: 100,
                repeats: ch.to_digit(10).unwrap_or(1) as u8,
                accent: false,
                nudge: 0,
            }),
            other => {
                return Err(format!(
                    "unexpected step symbol {other:?}; use '.', 'x', 'X' (accent), 'o' (ghost), '2'-'4' (ratchets), spaces, or '|'"
                ));
            }
        };
        if let Some(hit) = hit {
            hits.push((step as u8, hit));
        }
        step += 1;
    }
    Ok(hits)
}

/// Formats one lane of a [`Pattern`] variation as a bar-grouped ASCII grid (e.g. `x... x... x... x...`).
#[must_use]
pub fn format_step_grid(pattern: &Pattern, bank: u8, lane: u8) -> String {
    let mut out = String::new();
    // One group per beat: 4 sixteenths, 6 sixteenth-triplets, 8 32nds, 3 eighth-triplets.
    let beat = pattern.grid(lane).per_page() / 4;
    for step in 0..pattern.lane_steps(lane) {
        if step > 0 && step % beat == 0 {
            out.push(' ');
        }
        let ch = pattern.hit(bank, lane, step).map_or('.', hit_glyph);
        out.push(ch);
    }
    out
}

pub(crate) fn hit_glyph(hit: daw_core::steps::Hit) -> char {
    if hit.repeats > 1 {
        char::from_digit(u32::from(hit.repeats), 10).unwrap_or('x')
    } else if hit.accent {
        'X'
    } else if hit.velocity <= 64 {
        'o'
    } else {
        'x'
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::TimeSignature;

    #[test]
    fn fractional_bar_spans_follow_the_same_ruler_from_mid_bar() {
        let mut p = daw_core::Project::demo_4bar();
        p.transport.time_signature = daw_core::TimeSignature::default();
        p.signature_points = vec![daw_core::SignaturePoint {
            tick: 3840,
            signature: daw_core::TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        }];
        let meter = p.signature_map();
        for (start, bars, expected) in [
            (0, "2 bars", 6720),
            (1920, "1 bar", 3360),
            (1920, "0.5 bars", 1920),
            (3840, "0.5 bars", 1440),
            (0, "1 bar", 3840),
        ] {
            assert_eq!(
                parse_duration(&Value::String(bars.into()), &meter, start).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn malformed_position_objects_never_fall_back_to_the_downbeat() {
        let meter = SignatureMap::new(TimeSignature::FOUR_FOUR, &[]);
        use serde_json::json;
        for bad in [
            json!({"bar": "5"}),
            json!({"ticks": -1}),
            json!({"ticks": "19200"}),
            json!({"beat": null}),
            json!({"sixteenth": 1.5}),
            json!({"tick": false}),
            json!({"seconds": 2}),
            json!({}),
            json!({"ticks": 0, "bar": 5}),
            json!({"bar": 1, "beet": 3}),
        ] {
            assert!(parse_position(&bad, &meter).is_err(), "{bad}");
        }
        for (address, expected) in [
            (json!({"bar": 5}), 15360),
            (json!({"beat": 2}), 960),
            (json!({"sixteenth": 2, "tick": 7}), 247),
            (json!({"ticks": 0}), 0),
        ] {
            assert_eq!(parse_position(&address, &meter).unwrap(), expected);
        }
    }

    #[test]
    fn parses_pitches_and_formats_standard_octaves() {
        for (note, expected) in [
            ("C##4", 62),
            ("Dbb4", 60),
            ("F\u{1d12a}4", 67),
            ("B\u{1d12b}3", 57),
        ] {
            assert_eq!(parse_pitch(&Value::from(note)).unwrap(), expected);
        }
        assert!(parse_pitch(&Value::from("C2147483647")).is_err());
        assert_eq!(parse_pitch(&Value::from("C4")).unwrap(), 60);
        assert_eq!(parse_pitch(&Value::from("C2")).unwrap(), 36);
        assert_eq!(parse_pitch(&Value::from("F#2")).unwrap(), 42);
        assert_eq!(parse_pitch(&Value::from("Bb3")).unwrap(), 58);
        assert_eq!(parse_pitch(&Value::from("C-1")).unwrap(), 0);
        assert_eq!(parse_pitch(&Value::from(69)).unwrap(), 69);
        assert_eq!(format_pitch(60), "C4");
        assert_eq!(format_pitch(36), "C2");
    }

    #[test]
    fn parses_musical_positions_and_durations() {
        let meter = SignatureMap::new(TimeSignature::FOUR_FOUR, &[]);
        for invalid in ["1.5.1", "1:5:000", "1.4.4+240t"] {
            assert!(
                parse_position(&Value::from(invalid), &meter).is_err(),
                "{invalid}"
            );
        }
        assert_eq!(parse_position(&Value::from("1.1.1"), &meter).unwrap(), 0);
        assert_eq!(parse_position(&Value::from("2.1.1"), &meter).unwrap(), 3840);
        assert_eq!(
            parse_position(&Value::from("1.2.3"), &meter).unwrap(),
            960 + 480
        );
        assert_eq!(
            parse_position(&Value::from("02:3:120"), &meter).unwrap(),
            3840 + 1920 + 120
        );
        assert_eq!(
            parse_position(&Value::from("2 bars"), &meter).unwrap(),
            7680
        );
        assert_eq!(parse_position(&Value::from(1.5), &meter).unwrap(), 1440);

        assert_eq!(parse_duration(&Value::from("1/4"), &meter, 0).unwrap(), 960);
        assert_eq!(
            parse_duration(&Value::from("1/16"), &meter, 0).unwrap(),
            240
        );
        assert_eq!(
            parse_duration(&Value::from("1/8t"), &meter, 0).unwrap(),
            320
        );
        assert_eq!(
            parse_duration(&Value::from("1/4."), &meter, 0).unwrap(),
            1440
        );
    }

    #[test]
    fn fractional_beat_positions_stay_between_actual_beat_boundaries() {
        // The opening 5/4 bar is followed by a 360-tick pickup. The next
        // downbeat (beat 6 counting from zero) resets the grid to 7/8.
        let meter = SignatureMap::new(
            TimeSignature {
                numerator: 5,
                denominator: 4,
            },
            &[daw_core::SignaturePoint {
                tick: 5160,
                signature: TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
            }],
        );
        for (pos, expected) in [
            (4.5, 4320),
            (5.0, 4800),
            (5.25, 4890),
            (5.5, 4980),
            (5.75, 5070),
            (6.0, 5160),
            (6.5, 5400),
        ] {
            for input in [Value::from(pos), Value::from(format!("{pos} beats"))] {
                assert_eq!(parse_position(&input, &meter).unwrap(), expected, "{input}");
            }
        }
        // A duration in beats still uses the note value at its onset,
        // irrespective of a later meter marker that resets the bar ruler.
        assert_eq!(
            parse_duration(&Value::from(0.75), &meter, 4800).unwrap(),
            720
        );
    }

    #[test]
    fn position_remainders_round_trip_and_reject_invalid_suffixes() {
        let meter = SignatureMap::new(TimeSignature::FOUR_FOUR, &[]);
        for tick in [1, 239, 240, 247, 959, 3841] {
            let pos = format_bar_beat_sixteenth(tick, &meter);
            assert_eq!(parse_position(&Value::from(pos), &meter).unwrap(), tick);
        }
        let err = parse_position(&Value::from("1.3.1+320t"), &meter).unwrap_err();
        assert!(err.contains("1.3.2+80t"));
        assert_eq!(
            parse_position(&Value::from("1.3.2+80t"), &meter).unwrap(),
            2240
        );
        for invalid in ["1.1.2+7", "1.1.2+-1t", "1.1.2+240t", "1.1.2++7t", "1.2+7t"] {
            assert!(parse_position(&Value::from(invalid), &meter).is_err());
        }
    }

    #[test]
    fn beat_durations_use_the_meter_at_onset_and_fractions_use_ppq() {
        let meter = SignatureMap::new(
            TimeSignature {
                numerator: 6,
                denominator: 8,
            },
            &[daw_core::SignaturePoint {
                tick: 2880,
                signature: TimeSignature {
                    numerator: 2,
                    denominator: 2,
                },
            }],
        );
        for (start, beat_ticks) in [(0, 480), (2879, 480), (2880, 1920)] {
            for value in [Value::from(1), Value::from("1"), Value::from("1 beat")] {
                assert_eq!(parse_duration(&value, &meter, start).unwrap(), beat_ticks);
            }
            assert_eq!(
                parse_duration(&Value::from("1/4"), &meter, start).unwrap(),
                960
            );
            assert_eq!(
                parse_duration(&Value::from("1/8t"), &meter, start).unwrap(),
                320
            );
        }
    }

    #[test]
    fn parses_step_grids_and_lane_aliases() {
        assert_eq!(resolve_drum_lane(&Value::from("kick")).unwrap(), 0);
        assert_eq!(resolve_drum_lane(&Value::from("ch")).unwrap(), 2);
        assert_eq!(resolve_drum_lane(&Value::from(38)).unwrap(), 1);

        let hits = parse_step_grid("X..o | x.2. | .... | x...", 16, 100).unwrap();
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0].0, 0);
        assert!(hits[0].1.accent);
        assert_eq!(hits[1].0, 3);
        assert_eq!(hits[1].1.velocity, 50);
        assert_eq!(hits[3].0, 6);
        assert_eq!(hits[3].1.repeats, 2);
    }
}
