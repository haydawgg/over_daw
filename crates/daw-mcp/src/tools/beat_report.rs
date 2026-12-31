//! Musical lints over project MIDI, drum patterns and clip layout: the things
//! a producer flags on a first listen, computed without decoding audio.
use super::*;
pub(crate) mod review;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

const STEP: u64 = daw_core::steps::TICKS;
const MAX_BARS: u64 = 256;
const MAX_EVENTS: usize = 200_000;
// Codes that can be warnings (some are advisory-only for particular roles).
// Used in both the tool schema and runtime validation: a misspelled musical
// policy must not silently let a musician apply a preview without review.
pub(crate) const WARNING_CODES: &[&str] = &[
    "static_part",
    "inaudible_low_notes",
    "duplicate_notes",
    "flat_velocity",
    "kick_under_bass",
    "out_of_key",
    "unchanging_loop",
    "missing_fill",
    "flat_arrangement",
    "two_section_arrangement",
];
const MAX_FINDINGS: usize = 48;
const MAX_LISTED_BARS: usize = 16;
/// Starts closer than this (an eighth of a beat at 960 PPQ) count as together.
const TOGETHER: u64 = 120;
const KEY_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Drums,
    Bass,
    Melodic,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Drums => "drums",
            Self::Bass => "bass",
            Self::Melodic => "melodic",
        }
    }
}

struct Ev {
    attack: bool,
    choke: u8,
    open_hat: bool,
    rack_drum: Option<&'static str>,
    pitch: u8,
    velocity: u8,
    start: u64,
    end: u64,
}

impl Ev {
    fn drum(&self) -> &'static str {
        self.rack_drum.unwrap_or_else(|| drum_class(self.pitch))
    }
}
struct Part<'a> {
    track: &'a Track,
    role: Role,
    events: Vec<Ev>,
    /// Per-bar content fingerprint, 0 when the part is silent in that bar.
    bars: Vec<u64>,
}

/// Bar grid of the analyzed window: `starts[i]..starts[i + 1]` is bar `first + i`.
struct Grid {
    first: u64,
    starts: Vec<u64>,
}

impl Grid {
    fn count(&self) -> usize {
        self.starts.len() - 1
    }
    fn begin(&self) -> u64 {
        self.starts[0]
    }
    fn end(&self) -> u64 {
        self.starts[self.count()]
    }
    /// Window-relative bar index of a tick inside the window.
    fn index(&self, tick: u64) -> usize {
        self.starts
            .partition_point(|&s| s <= tick)
            .saturating_sub(1)
    }
    /// One-based song bar number of a window-relative index.
    fn number(&self, index: usize) -> u64 {
        self.first + index as u64 + 1
    }
    fn bar_of(&self, tick: u64) -> u64 {
        self.number(self.index(tick))
    }
}

#[derive(Default)]
struct Report {
    findings: Vec<Value>,
}

impl Report {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        severity: &str,
        code: &str,
        track: Option<&Track>,
        bars: &[u64],
        message: String,
        fix: &str,
        extra: Value,
    ) {
        debug_assert!(severity != "warn" || WARNING_CODES.contains(&code));
        let mut f = json!({"severity":severity,"code":code,"message":message,"fix":fix});
        if let Some(t) = track {
            f["track_id"] = json!(t.id);
            f["track"] = json!(t.name);
        }
        if !bars.is_empty() {
            f["bars"] = json!(bars);
        }
        if let Value::Object(more) = extra {
            f.as_object_mut().unwrap().extend(more);
        }
        self.findings.push(f);
    }
}

pub(super) fn drum_class(pitch: u8) -> &'static str {
    match pitch {
        35 | 36 => "kick",
        37 | 38 | 40 => "snare",
        39 => "clap",
        42 | 44 | 46 => "hats",
        49 | 51 | 52 | 53 | 55 | 57 | 59 => "cymbals",
        41 | 43 | 45 | 47 | 48 | 50 => "toms",
        _ => "percussion",
    }
}

/// Message noun for a drum class or pitched part, e.g. "kick hits".
fn hits_noun(class: &str) -> &'static str {
    match class {
        "kick" => "kick hits",
        "snare" => "snare hits",
        "clap" => "clap hits",
        "hats" => "hat hits",
        "cymbals" => "cymbal hits",
        "toms" => "tom hits",
        "percussion" => "percussion hits",
        _ => "notes",
    }
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish().max(1)
}

fn window(p: &Project, a: &Map<String, Value>) -> Result<(Grid, bool), String> {
    let meter = p.signature_map();
    let first = a
        .get("start")
        .map(|v| parse_position(v, &meter))
        .transpose()?
        .map_or(0, |tick| meter.bar_index(tick));
    let requested = a
        .get("bars")
        .map(|v| {
            v.as_u64()
                .filter(|n| (1..=MAX_BARS).contains(n))
                .ok_or("bars must be 1..256")
        })
        .transpose()?;
    let (count, truncated) = match requested {
        Some(n) => (n, false),
        None => {
            let end = p.content_end_tick();
            let last = if end == 0 {
                0
            } else {
                meter.bar_index(end - 1) + 1
            };
            let n = last.saturating_sub(first);
            (n.min(MAX_BARS), n > MAX_BARS)
        }
    };
    let starts = (0..=count).map(|i| meter.bar_tick(first + i)).collect();
    Ok((Grid { first, starts }, truncated))
}

fn role_of(t: &Track, events: &[Ev], pitched_rack: bool) -> Role {
    if !pitched_rack
        && (crate::plugins::is_drum_track(t) || t.clips.iter().any(|c| c.pattern.is_some()))
    {
        return Role::Drums;
    }
    let name = t.name.to_ascii_lowercase();
    if name.contains("bass") || name.contains("808") {
        return Role::Bass;
    }
    let mut pitches = events.iter().map(|e| e.pitch).collect::<Vec<_>>();
    if pitches.is_empty() {
        return Role::Melodic;
    }
    pitches.sort_unstable();
    if pitches[pitches.len() / 2] < 48 {
        Role::Bass
    } else {
        Role::Melodic
    }
}

#[derive(Default)]
struct UnplayableRackHits {
    empty: usize,
    out_of_range: usize,
}

#[derive(Default)]
struct EventBudget {
    used: usize,
    truncated: bool,
    unplayable_rack_hits: BTreeMap<u64, UnplayableRackHits>,
}

fn rack_variations(t: &Track) -> Option<daw_plugins::RackVariations> {
    let cfg = t
        .clap_instrument
        .as_ref()
        .filter(|c| !c.bypassed && c.plugin_id == DRUM_RACK_ID)?;
    let values = crate::plugins::parse_odp1_values(&cfg.state_blob);
    let param = |id| {
        values
            .iter()
            .find(|(key, _)| *key == id)
            .map_or(0., |(_, v)| *v as f32)
    };
    Some(daw_plugins::RackVariations::new(
        param(20),
        param(21),
        param(22),
    ))
}

/// Count attacks before the window without expanding every loop in the song.
fn previous_triggers(t: &Track, key: u8, until: u64) -> usize {
    let mut total = 0;
    for clip in t.clips.iter().filter(|c| !c.muted && c.start_tick < until) {
        let end = (until - clip.start_tick).min(clip.length_ticks);
        let cycle = clip.editable_midi_ticks().max(1);
        for n in &clip.notes {
            if n.pitch == key && n.start_tick < cycle && n.start_tick < end {
                total += (end - n.start_tick).div_ceil(cycle) as usize;
            }
        }
    }
    total
}

/// Reads a track's notes and audio placements inside the window.
fn collect<'a>(t: &'a Track, grid: &Grid, budget: &mut EventBudget) -> Vec<Part<'a>> {
    let RackPitches {
        mapped,
        chokes,
        open_hats,
        classes,
        muted,
        empty,
        is_rack,
    } = rack_pitches(t);
    let sampled_drum = crate::plugins::sampled_drum_class(t);
    let mut pitched = Vec::new();
    let (ws, we) = (grid.begin(), grid.end());
    let mut events = Vec::new();
    let variations = rack_variations(t);
    let round_robin = variations.and_then(|v| v.round_robin_key());
    let mut occurrences = Vec::new();
    for c in t.clips.iter().filter(|c| {
        !t.is_frozen()
            && !c.muted
            && c.start_tick < we
            && c.start_tick.saturating_add(c.length_ticks) > ws
    }) {
        for (n, x, y) in c.note_occurrences_in(ws.saturating_sub(c.start_tick), we - c.start_tick) {
            let start = c.start_tick.saturating_add(x);
            if start >= we {
                continue;
            }
            if budget.used == MAX_EVENTS {
                budget.truncated = true;
                break;
            }
            budget.used += 1;
            occurrences.push((start, c.start_tick.saturating_add(y).min(we), n));
        }
    }
    // The project can store clips and notes out of playback order.
    let mut cycle = 0;
    if let Some(key) = round_robin {
        occurrences.sort_by_key(|&(start, _, _)| start);
        cycle = previous_triggers(t, key, ws);
        // Sustaining attacks before the window also appear in occurrences.
        cycle = cycle.saturating_sub(
            occurrences
                .iter()
                .filter(|(start, _, n)| *start < ws && n.pitch == key)
                .count(),
        );
    }
    for (start, end, n) in occurrences {
        let pad = n
            .pitch
            .checked_sub(daw_plugins::RACK_BASE_KEY)
            .map(usize::from)
            .filter(|i| *i < mapped.len());
        if pad.is_some_and(|i| muted[i]) {
            continue;
        }
        let pad = pad.map(|i| {
            variations.map_or(i, |v| {
                v.select(i, f32::from(n.velocity) / 127., &mut cycle, |slot| {
                    !muted[slot] && !empty[slot]
                })
            })
        });
        // The actual 16-pad Drum Rack never starts a voice for a
        // different key or a pad without a source. Keep the written
        // MIDI intact, but don't let these silent triggers masquerade
        // as instrument attacks, drum lanes or pitched evidence.
        if is_rack && (pad.is_none() || pad.is_some_and(|i| empty[i])) {
            if start >= ws {
                let hits = budget.unplayable_rack_hits.entry(t.id).or_default();
                if pad.is_none() {
                    hits.out_of_range += 1;
                } else {
                    hits.empty += 1;
                }
            }
            continue;
        }
        let note = pad.and_then(|i| mapped[i]);
        let dest = if note.is_some() {
            &mut pitched
        } else {
            &mut events
        };
        dest.push(Ev {
            attack: start >= ws,
            choke: pad.map_or(0, |i| chokes[i]),
            open_hat: pad.is_some_and(|i| open_hats[i]),
            rack_drum: sampled_drum.or_else(|| pad.and_then(|i| classes[i])),
            pitch: note.unwrap_or(n.pitch),
            velocity: n.velocity,
            start,
            end,
        });
    }
    let mut parts = Vec::with_capacity(2);
    if !pitched.is_empty() {
        parts.push(make_part(t, grid, pitched, true));
    }
    if !events.is_empty() || !t.playback_audio_clips().is_empty() {
        parts.push(make_part(t, grid, events, false));
    }
    parts
}

fn make_part<'a>(t: &'a Track, grid: &Grid, mut events: Vec<Ev>, pitched_rack: bool) -> Part<'a> {
    let (ws, we) = (grid.begin(), grid.end());
    events.sort_unstable_by_key(|e| (e.start, e.pitch));
    let mut midi = vec![Vec::new(); grid.count()];
    for e in &events {
        for bar in grid.index(e.start.max(ws))..grid.count() {
            let bs = grid.starts[bar];
            if bs >= e.end {
                break;
            }
            let be = grid.starts[bar + 1];
            // Preserve how far before this bar a held note began, not merely
            // that it is held. An uninterrupted pad is not a retriggered loop.
            // The final boolean distinguishes pre-bar distance from a new attack.
            midi[bar].push((
                e.pitch,
                e.start.abs_diff(bs),
                e.velocity,
                e.end.min(be) - bs,
                e.start < bs,
            ));
        }
    }
    let mut audio = vec![Vec::new(); grid.count()];
    for c in t
        .playback_audio_clips()
        .iter()
        // Like the audio renderer, an exactly zero-gain clip contributes
        // nothing, even when its media remains on the timeline. MIDI on the
        // same track is still handled independently above.
        .filter(|c| !c.muted && c.gain > 0.0 && !pitched_rack)
    {
        let (s, e) = (c.start_tick, c.start_tick.saturating_add(c.length_ticks));
        if s >= we || e <= ws {
            continue;
        }
        for bar in grid.index(s.max(ws))..grid.count() {
            let (bs, be) = (grid.starts[bar], grid.starts[bar + 1]);
            if bs >= e {
                break;
            }
            if be <= s {
                continue;
            }
            let into = bs.saturating_sub(s);
            let source = if c.looped {
                into % c.loop_cycle_ticks()
            } else {
                into
            };
            // A file and source position alone do not identify the audio
            // edit in this bar. Clip gain, audible extent and active fade
            // geometry can differentiate an otherwise repeated placement.
            // Encode fades relative to the occupied window, but ignore a
            // fade already finished outside it (IDs/names are irrelevant).
            // This is edit metadata, not a waveform or perceptual claim.
            let first = s.max(bs);
            let last = e.min(be);
            let in_elapsed = c.fade_in_offset_ticks.saturating_add(first - s);
            let out_elapsed = c.fade_out_offset_ticks.saturating_add(e - last);
            let fade_in = (in_elapsed < c.fade_in_ticks).then_some((
                c.fade_in_ticks,
                in_elapsed,
                c.fade_in_curve.label(),
            ));
            let fade_out = (out_elapsed < c.fade_out_ticks).then_some((
                c.fade_out_ticks,
                out_elapsed,
                c.fade_out_curve.label(),
            ));
            let norm = |v: f64| if v == 0.0 { 0.0 } else { v };
            let norm_f32 = |v: f32| if v == 0.0 { 0.0 } else { v };
            audio[bar].push((
                c.file_path.as_str(),
                source,
                first - bs,
                last - bs,
                norm(c.offset_secs).to_bits(),
                norm_f32(c.gain).to_bits(),
                c.pitch_semitones,
                norm_f32(c.detune_cents).to_bits(),
                fade_in,
                fade_out,
            ));
        }
    }
    let bars = midi
        .iter_mut()
        .zip(audio.iter_mut())
        .map(|(m, a)| {
            if m.is_empty() && a.is_empty() {
                return 0;
            }
            m.sort_unstable();
            a.sort_unstable();
            hash_of(&(&*m, &*a))
        })
        .collect();
    let role = role_of(t, &events, pitched_rack);
    Part {
        track: t,
        role,
        events,
        bars,
    }
}

fn scale_of(key: &str) -> Option<[bool; 12]> {
    let (root, mode) = key.split_once(' ')?;
    let root = KEY_NAMES.iter().position(|n| *n == root)?;
    // Minor allows the raised seventh (harmonic minor) used by most dark genres.
    let degrees: &[usize] = if mode == "minor" {
        &[0, 2, 3, 5, 7, 8, 10, 11]
    } else {
        &[0, 2, 4, 5, 7, 9, 11]
    };
    let mut allowed = [false; 12];
    for d in degrees {
        allowed[(root + d) % 12] = true;
    }
    Some(allowed)
}

/// The whole-song beat_report a bounce carries, so the final bounce also
/// checks the notes of the version it rendered. Per-part stats are left out.
pub(crate) fn for_bounce(p: &Project) -> Value {
    let mut r = match report(p, &Map::new()) {
        Ok(r) => r,
        Err(e) => return json!({"error": e}),
    };
    if let Some(m) = r.as_object_mut() {
        m.remove("parts");
    }
    if r["partial"] == true {
        return r;
    }
    let warnings = r["warnings"].as_u64().unwrap_or(0);
    let nothing = r["window"]["bar_count"] == 0;
    r["verdict"] = json!(match (nothing, warnings) {
        (true, _) => "Nothing to analyze: the song has no MIDI or audio.".to_owned(),
        (_, 0) => "No beat_report warnings on the bounced version.".to_owned(),
        (_, n) => format!(
            "{n} beat_report warning(s) on the bounced version. Fix them (or tell the user why they stay), then bounce again."
        ),
    });
    r
}

pub(super) fn report(p: &Project, a: &Map<String, Value>) -> Result<Value, String> {
    let mut result = full_report(p, a)?;
    if let Some(findings) = result["findings"].as_array_mut() {
        findings.truncate(MAX_FINDINGS);
        for f in findings {
            limit_bars(f);
        }
    }
    Ok(result)
}

fn limit_bars(f: &mut Value) {
    if let Some(bars) = f.get_mut("bars").and_then(Value::as_array_mut)
        && bars.len() > MAX_LISTED_BARS
    {
        let extra = bars.len() - MAX_LISTED_BARS;
        bars.truncate(MAX_LISTED_BARS);
        f["more_bars"] = json!(extra);
    }
}

/// Build the project-wide evidence once per snapshot/window, not once per track.
/// Preserve broad possible-route coverage when the bounded timeline is exhausted.
fn score_audience(p: &Project, grid: &Grid) -> HashSet<u64> {
    #[cfg(test)]
    AUDIENCE_BUILDS.with(|n| n.set(n.get() + 1));
    if let Some(ids) = super::context::score_route_ids(p, grid.begin(), grid.end()) {
        return ids;
    }
    let solo = p.tracks.iter().any(|t| t.solo && !t.is_return());
    p.tracks
        .iter()
        .filter(|t| {
            !t.muted
                && !t.is_vca()
                && crate::tools::master_path_during(p, t, [grid.begin(), grid.end()])
                && (!solo || t.is_return() || Track::solo_audible(t, &p.tracks))
        })
        .map(|t| t.id)
        .collect()
}
#[cfg(test)]
std::thread_local! { pub(super) static AUDIENCE_BUILDS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)}; }

fn holds_bus_input(t: &Track) -> bool {
    (t.is_group() || t.is_return()) && t.clap_effects.iter().any(|c| !c.bypassed)
}

// Apply display limits only after counting and comparing findings.
pub(super) fn full_report(p: &Project, a: &Map<String, Value>) -> Result<Value, String> {
    let only = a
        .get("track")
        .map(|_| resolve_track_id(p, a, "track"))
        .transpose()?;
    let (grid, truncated_bars) = window(p, a)?;
    let mut skipped = Vec::new();
    let mut budget = EventBudget::default();
    let mut parts = Vec::new();
    if grid.count() > 0 {
        let audience = score_audience(p, &grid);
        for t in &p.tracks {
            if t.muted {
                skipped.push(json!({"track_id":t.id,"track":t.name,"reason":"muted"}));
                continue;
            }
            if !audience.contains(&t.id) {
                skipped.push(json!({"track_id":t.id,"track":t.name,"reason":"no audible Master route or solo masks track in this window"}));
                continue;
            }
            parts.extend(
                collect(t, &grid, &mut budget)
                    .into_iter()
                    .filter(|part| part.bars.iter().any(|&b| b != 0)),
            );
        }
    }
    let mut r = Report::default();
    let count = grid.count();
    // Preserve intentionally parked triggers as editable MIDI and surface
    // why they are not currently musical evidence. Informational only: an
    // empty palette slot can be a deliberate work in progress.
    for (&id, hits) in &budget.unplayable_rack_hits {
        if let Some(t) = p.track(id) {
            r.add("info", "inactive_rack_hits", Some(t), &[], format!(
                "{} has {} attack(s) on empty Drum Rack pads and {} outside the rack's playable MIDI keys (36–51). Those triggers cannot start a voice and are not counted in the audible musical evidence.",t.name,hits.empty,hits.out_of_range),
                "Load the intended sample into the pad or remap the note to the correct rack key. Keep intentional placeholder MIDI if needed.",
                json!({"empty_pad_hits":hits.empty,"out_of_range_hits":hits.out_of_range}));
        }
    }

    // Per-part lints.
    for part in &parts {
        let t = part.track;
        let ev = &part.events;
        lint_duplicates(&mut r, &grid, part);
        lint_velocity(&mut r, part);
        if part.role == Role::Drums {
            lint_grid(&mut r, part);
        }
        let active = part.bars.iter().filter(|&&b| b != 0).count();
        let distinct = part
            .bars
            .iter()
            .filter(|&&b| b != 0)
            .collect::<HashSet<_>>()
            .len();
        if active >= 8 && distinct == 1 && !ev.is_empty() {
            let drums = part.role == Role::Drums;
            r.add(
                if drums { "warn" } else { "info" },
                "static_part",
                Some(t),
                &[],
                format!("{} plays one identical bar in all {active} bars it appears in.", t.name),
                if drums {
                    "Write variation B (a moved kick, an extra hat or ghost snare) and a fill variation D, then chain them, e.g. [\"A\",\"A\",\"A\",\"B\",\"A\",\"A\",\"A\",\"D\"]."
                } else {
                    "Vary the part every 4 or 8 bars: a different chord inversion, a rest, an octave change or a new rhythm in the last bar."
                },
                Value::Null,
            );
        }
        if part.role != Role::Drums {
            let low = ev
                .iter()
                .filter(|e| e.pitch < 24)
                .map(|e| grid.bar_of(e.start))
                .collect::<BTreeSet<_>>();
            let n = ev.iter().filter(|e| e.pitch < 24).count();
            if n > 0 {
                r.add(
                    "warn",
                    "inaudible_low_notes",
                    Some(t),
                    &low.into_iter().collect::<Vec<_>>(),
                    format!(
                        "{n} note(s) on {} are below C1 (MIDI 24), under most speakers' range.",
                        t.name
                    ),
                    "Transpose them up an octave with transform_notes; keep bass and 808 roughly between E1 and C3 (MIDI 28-48).",
                    Value::Null,
                );
            }
        }
    }

    let drum_ids = parts
        .iter()
        .filter(|p| p.role == Role::Drums)
        .map(|p| p.track.id)
        .collect::<HashSet<_>>();
    lint_low_end(&mut r, &grid, &parts, &drum_ids);
    let key = lint_key(&mut r, &grid, &parts);

    // Song-level lints need every part, so a track filter skips them.
    if only.is_none() && count > 0 {
        let mix = (0..count)
            .map(|i| {
                let bars = parts
                    .iter()
                    .filter(|p| p.bars[i] != 0)
                    .map(|p| (p.track.id, p.bars[i]))
                    .collect::<Vec<_>>();
                if bars.is_empty() { 0 } else { hash_of(&bars) }
            })
            .collect::<Vec<_>>();
        lint_repetition(&mut r, &grid, &mix);
        lint_fills(&mut r, &grid, p, &parts);
        lint_arrangement(&mut r, &grid, &parts, &mix);
        lint_missing_parts(&mut r, &parts);
    }

    if let Some(id) = only {
        r.findings.retain(|f| f["track_id"] == id);
    }
    r.findings
        .sort_by_key(|f| u8::from(f["severity"] != "warn"));
    let total = r.findings.len();
    let warnings = r
        .findings
        .iter()
        .filter(|f| f["severity"] == "warn")
        .count();
    let partial = truncated_bars || budget.truncated;
    let verdict = match (count, warnings) {
        (_, n) if partial => {
            let mut note = format!("Partial beat check of bars {}–{} found {n} warning(s).",grid.number(0),grid.first + count as u64);
            if budget.truncated {
                note.push_str(" Event limit reached. Recheck this range in shorter windows.");
            }
            if truncated_bars {
                note.push_str(&format!(" Continue beat_report at bar {}.",grid.number(count)));
            }
            note
        }
        (0, _) => "Nothing to analyze: the window has no MIDI or audio.".to_owned(),
        (_, 0) => {
            "No warnings. Before you finish, bounce_and_analyze the final version: it repeats this check and measures loudness. Then let the user listen.".to_owned()
        }
        (_, n) => format!(
            "{n} warning(s). Fix them (or tell the user why they stay), then run beat_report again."
        ),
    };
    let stats = parts
        .iter()
        .filter(|p| only.is_none_or(|id| id == p.track.id))
        .map(|p| part_stats(p))
        .collect::<Vec<_>>();
    Ok(json!({
        "window":{"first_bar":grid.number(0),"last_bar":grid.first + count as u64,"bar_count":count,"truncated":truncated_bars},
        "key_estimate":key,
        "verdict":verdict,
        "warnings":warnings,
        "findings":r.findings,
        "findings_total":total,
        "parts":stats,
        "skipped":skipped,
        "partial":partial,
        "events_truncated":budget.truncated,
        "basis":"MIDI, drum patterns and audio clip placement, gain, occupied span and active fades with a possible audible Master path in this window. Zero-gain audio clips and confirmed empty/unreachable Drum Rack note triggers are excluded; legacy unmeasured sample references remain possible sources. No audio is decoded and plug-in sound is unknown. Thresholds are genre-neutral heuristics: fix warnings or say why they stay. See overdaw://guide/beats.",
    }))
}

fn part_stats(p: &Part) -> Value {
    let ev = &p.events;
    let mut s = json!({
        "track_id":p.track.id,"track":p.track.name,"role":p.role.label(),"notes":ev.iter().filter(|e|e.attack).count(),"held_at_start":ev.iter().filter(|e|!e.attack).count(),
        "bars_active":p.bars.iter().filter(|&&b| b != 0).count(),
    });
    if !ev.is_empty() {
        let min = ev.iter().map(|e| e.velocity).min().unwrap_or(0);
        let max = ev.iter().map(|e| e.velocity).max().unwrap_or(0);
        s["velocity"] = json!([min, max]);
        s["distinct_velocities"] =
            json!(ev.iter().map(|e| e.velocity).collect::<HashSet<_>>().len());
    }
    if p.role == Role::Drums && !ev.is_empty() {
        if let Some(class) = crate::plugins::sampled_drum_class(p.track) {
            s["role_evidence"] = json!({"kind":"single_root_one_shot_sample_metadata","class":class,
                "audio_verified":false});
        }
        let lanes = ev.iter().map(|e| e.drum()).collect::<BTreeSet<_>>();
        let attacks = ev.iter().filter(|e| e.attack).count();
        let off = ev
            .iter()
            .filter(|e| e.attack && e.start % STEP != 0)
            .count();
        s["lanes"] = json!(lanes);
        s["off_grid_pct"] = json!((off * 100 / attacks.max(1)) as u64);
    }
    s
}

fn lint_duplicates(r: &mut Report, grid: &Grid, part: &Part) {
    let mut seen = HashSet::new();
    let mut bars = BTreeSet::new();
    let mut dups = 0;
    for e in &part.events {
        if !seen.insert((e.pitch, e.start)) {
            dups += 1;
            bars.insert(grid.bar_of(e.start));
        }
    }
    if dups > 0 {
        r.add(
            "warn",
            "duplicate_notes",
            Some(part.track),
            &bars.into_iter().collect::<Vec<_>>(),
            format!(
                "{dups} note(s) on {} are stacked on another note of the same pitch and start, which usually means a part was written twice.",
                part.track.name
            ),
            "Rewrite the clip with write_midi_notes mode \"replace\", or delete the extra copies by note ID with edit_midi_notes. Check for overlapping clips on the track.",
            Value::Null,
        );
    }
}

fn lint_velocity(r: &mut Report, part: &Part) {
    let mut groups: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for e in &part.events {
        let class = if part.role == Role::Drums {
            e.drum()
        } else {
            "notes"
        };
        groups.entry(class).or_default().push(e.velocity);
    }
    for (class, vels) in groups {
        let (min, max) = (
            *vels.iter().min().unwrap_or(&0),
            *vels.iter().max().unwrap_or(&0),
        );
        let drums = part.role == Role::Drums;
        if vels.len() < 8 || max - min > if drums { 6 } else { 4 } {
            continue;
        }
        r.add(
            if drums { "warn" } else { "info" },
            "flat_velocity",
            Some(part.track),
            &[],
            if min == max {
                format!("All {} {} on {} are at velocity {min}.", vels.len(), hits_noun(class), part.track.name)
            } else {
                format!("All {} {} on {} sit between velocity {min} and {max}.", vels.len(), hits_noun(class), part.track.name)
            },
            if drums {
                "Accent downbeats and backbeats (110-127), keep normal hits 85-100, alternate hat velocities (e.g. 100/70) and add ghost notes at 30-60 (`o` in a grid, or step objects with velocity)."
            } else {
                "Shape the phrase: louder on strong beats and phrase peaks, softer on passing notes, or humanize with transform_notes velocity_range 8-15."
            },
            json!({"velocity":[min,max],"lane":class}),
        );
    }
}

fn lint_grid(r: &mut Report, part: &Part) {
    let hats = part
        .events
        .iter()
        .filter(|e| e.attack && e.drum() == "hats")
        .collect::<Vec<_>>();
    if hats.len() < 16 || hats.iter().any(|e| e.start % STEP != 0) {
        return;
    }
    let odd = hats.iter().any(|e| (e.start / STEP) % 2 == 1);
    r.add(
        "info",
        "rigid_hats",
        Some(part.track),
        &[],
        if odd {
            format!("All {} hat hits on {} are exactly on the 16th grid.", hats.len(), part.track.name)
        } else {
            format!("The hats on {} only play straight 8ths on the grid, which swing cannot move.", part.track.name)
        },
        "For hip hop, lo-fi and house add per-lane swing (closed_hat 8-24) with 16th hats or ghost notes, or nudge selected hits with upsert_drum_pattern timing. Straight hats are right for trap, drill and techno.",
        Value::Null,
    );
}

fn lint_low_end(r: &mut Report, grid: &Grid, parts: &[Part], drum_ids: &HashSet<u64>) {
    let mut kicks = parts
        .iter()
        .filter(|p| p.role == Role::Drums)
        .flat_map(|p| p.events.iter())
        .filter(|e| e.attack && e.drum() == "kick")
        .map(|e| e.start)
        .collect::<Vec<_>>();
    kicks.sort_unstable();
    kicks.dedup();
    if kicks.is_empty() {
        return;
    }
    for part in parts.iter().filter(|p| p.role == Role::Bass) {
        let t = part.track;
        let sidechained = t
            .clap_effects
            .iter()
            .any(|fx| !fx.bypassed && fx.sidechain_track_id.is_some_and(|s| drum_ids.contains(&s)));
        let span = (
            part.events.first().map_or(0, |e| e.start),
            part.events.iter().map(|e| e.end).max().unwrap_or(0),
        );
        let in_span = kicks.iter().filter(|&&k| k >= span.0 && k < span.1).count();
        // Sweep: the latest end among bass notes that began clearly before each kick.
        let mut i = 0;
        let mut latest_end = 0;
        let mut masked = Vec::new();
        for &k in &kicks {
            while i < part.events.len() && part.events[i].start + TOGETHER <= k {
                latest_end = latest_end.max(part.events[i].end);
                i += 1;
            }
            if latest_end > k + TOGETHER {
                masked.push(k);
            }
        }
        let locked = part
            .events
            .iter()
            .filter(|e| {
                if !e.attack {
                    return false;
                }
                let at = kicks.partition_point(|&k| k + TOGETHER <= e.start);
                kicks.get(at).is_some_and(|&k| k < e.start + TOGETHER)
            })
            .count();
        if !sidechained && masked.len() >= 4 && masked.len() * 4 >= in_span {
            let bars = masked
                .iter()
                .map(|&k| grid.bar_of(k))
                .collect::<BTreeSet<_>>();
            r.add(
                "warn",
                "kick_under_bass",
                Some(t),
                &bars.into_iter().collect::<Vec<_>>(),
                format!(
                    "{} of {in_span} kicks land while a {} note that started earlier is still sounding, so the two fight for the low end.",
                    masked.len(),
                    t.name
                ),
                "Start bass notes with the kick or end them before it, or mount a Compressor on this track and set_sidechain from the drum track.",
                json!({"bass_notes_with_kick_pct": (locked * 100 / part.events.iter().filter(|e|e.attack).count().max(1)) as u64}),
            );
        }
    }
}

fn lint_key(r: &mut Report, grid: &Grid, parts: &[Part]) -> Option<String> {
    let mut weights = [0f64; 12];
    for e in parts
        .iter()
        .filter(|p| p.role != Role::Drums)
        .flat_map(|p| p.events.iter())
    {
        weights[usize::from(e.pitch % 12)] +=
            e.end.saturating_sub(e.start.max(grid.begin())).max(1) as f64;
    }
    let key = super::context::estimate(&weights, false)?;
    let allowed = scale_of(&key)?;
    for part in parts
        .iter()
        .filter(|p| p.role != Role::Drums && p.events.len() >= 8)
    {
        let mut total = 0u64;
        let mut out = 0u64;
        let mut pitches = BTreeSet::new();
        let mut bars = BTreeSet::new();
        for e in &part.events {
            let d = e.end.saturating_sub(e.start.max(grid.begin())).max(1);
            total += d;
            if !allowed[usize::from(e.pitch % 12)] {
                out += d;
                pitches.insert(KEY_NAMES[usize::from(e.pitch % 12)]);
                bars.insert(grid.bar_of(e.start));
            }
        }
        let pct = out * 100 / total.max(1);
        if pct < 5 {
            continue;
        }
        r.add(
            if pct >= 15 { "warn" } else { "info" },
            "out_of_key",
            Some(part.track),
            &bars.into_iter().collect::<Vec<_>>(),
            format!(
                "{pct}% of {}'s note time is outside the estimated key of {key} ({}).",
                part.track.name,
                pitches.into_iter().collect::<Vec<_>>().join(", ")
            ),
            "Move those notes to scale tones with edit_midi_notes, unless they are deliberate passing or borrowed chords. Confirm the key with analyze_harmony.",
            json!({"out_of_key_pct":pct}),
        );
    }
    Some(key)
}

fn lint_repetition(r: &mut Report, grid: &Grid, mix: &[u64]) {
    let mut spans = Vec::new();
    for period in [1usize, 2, 4] {
        let threshold = if period == 4 { 16 } else { 8 };
        let mut run = 0;
        for i in period..=mix.len() {
            if i < mix.len() && mix[i] != 0 && mix[i] == mix[i - period] {
                run += 1;
                continue;
            }
            let len = run + period;
            if run > 0 && len >= threshold {
                spans.push((len, i - len, period));
            }
            run = 0;
        }
    }
    spans.sort_by_key(|&(len, start, period)| (std::cmp::Reverse(len), period, start));
    let mut taken: Vec<(usize, usize)> = Vec::new();
    for (len, start, period) in spans {
        if taken.len() == 3 || taken.iter().any(|&(s, l)| start < s + l && s < start + len) {
            continue;
        }
        taken.push((start, len));
        let (a, b) = (grid.number(start), grid.number(start + len - 1));
        r.add(
            "warn",
            "unchanging_loop",
            None,
            &[],
            format!(
                "Bars {a}-{b} repeat the same {period}-bar loop {} times with no change in any part.",
                len / period
            ),
            "Change something every 4 bars and fill every 8: drop or add a layer, switch drum variation, move the bass, or mute the kick for the bar before a new section.",
            json!({"range":[a,b],"loop_bars":period}),
        );
    }
}

fn lint_fills(r: &mut Report, grid: &Grid, project: &Project, parts: &[Part]) {
    let count = grid.count();
    let drums = (0..count)
        .map(|i| {
            let bars = parts
                .iter()
                .filter(|p| p.role == Role::Drums && p.bars[i] != 0)
                .map(|p| (p.track.id, p.bars[i]))
                .collect::<Vec<_>>();
            if bars.is_empty() { 0 } else { hash_of(&bars) }
        })
        .collect::<Vec<_>>();
    // Section starts inside the window (not its first bar) are phrase changes.
    let mut boundaries = project
        .sections()
        .iter()
        .filter(|s| s.start_tick > grid.begin() && s.start_tick < grid.end())
        .map(|s| grid.index(s.start_tick))
        .collect::<Vec<_>>();
    if boundaries.is_empty() && count >= 16 {
        boundaries = (8..count).step_by(8).collect();
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut missing = Vec::new();
    let mut phrase_start = 0;
    for b in boundaries {
        if b < 2 || b >= count {
            continue;
        }
        let last = b - 1;
        // A fill is a bar unlike any other in its phrase.
        if drums[last] != 0
            && drums[b] != 0
            && last > phrase_start
            && drums[phrase_start..last].contains(&drums[last])
        {
            missing.push(grid.number(last));
        }
        phrase_start = b;
    }
    if !missing.is_empty() {
        r.add(
            "warn",
            "missing_fill",
            None,
            &missing,
            format!(
                "The drums play an ordinary bar right before {} phrase change(s); the listed bars are where a fill or drop-out belongs.",
                missing.len()
            ),
            "Write a fill variation (D) with a snare or tom roll, ratchets ('2'-'4'), an open hat or a crash, and put it last in the chain; or empty the bar before a new section.",
            Value::Null,
        );
    }
}

fn lint_arrangement(r: &mut Report, grid: &Grid, parts: &[Part], mix: &[u64]) {
    let count = grid.count();
    let sets = (0..count)
        .map(|i| {
            parts
                .iter()
                .filter(|p| p.bars[i] != 0)
                .map(|p| p.track.id)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let filled = sets
        .iter()
        .filter(|s| !s.is_empty())
        .collect::<HashSet<_>>();
    if count >= 16 && filled.len() == 1 && filled.iter().next().is_some_and(|s| s.len() >= 2) {
        r.add(
            "warn",
            "flat_arrangement",
            None,
            &[],
            format!("The same {} parts play in every bar: no intro, breakdown or build.", filled.iter().next().map_or(0, |s| s.len())),
            "Start with fewer parts, drop the drums or bass for a breakdown, and bring a layer in for the hook; edit_clips or edit_arrangement can split and remove parts per section.",
            Value::Null,
        );
    }
    // Sections: contiguous non-empty passages lasting 2+ bars so A-B-A counts as 3.
    let deduped: Vec<Vec<u64>> = sets
        .iter()
        .map(|s| {
            let mut v = s.clone();
            v.dedup();
            v
        })
        .collect();
    let mut runs: Vec<(usize, usize, &Vec<u64>)> = Vec::new();
    for (i, s) in deduped.iter().enumerate() {
        match runs.last_mut() {
            Some((_, end, last)) if *last == s => *end = i,
            _ => runs.push((i, i, s)),
        }
    }
    let long_non_empty: Vec<_> = runs
        .iter()
        .filter(|&&(a, b, s)| !s.is_empty() && b - a + 1 >= 2)
        .collect();
    let sections = long_non_empty.len();
    if count >= 8 && sections == 2 {
        let name = |id: &u64| {
            parts
                .iter()
                .find(|p| p.track.id == *id)
                .map_or("?", |p| p.track.name.as_str())
        };
        let layout = runs
            .iter()
            .map(|&(a, b, s)| {
                let names = if s.is_empty() {
                    "silence".to_owned()
                } else {
                    s.iter().map(name).collect::<Vec<_>>().join(", ")
                };
                if a == b {
                    format!("bar {}: {names}", grid.number(a))
                } else {
                    format!("bars {}–{}: {names}", grid.number(a), grid.number(b))
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        let builds_to_all = long_non_empty[0].2.len() < long_non_empty[1].2.len()
            && long_non_empty[0]
                .2
                .iter()
                .all(|id| long_non_empty[1].2.contains(id));
        let detail = if builds_to_all {
            format!(
                "Only two sections ({layout}). An intro and then every part to the end still sounds like a loop."
            )
        } else {
            format!("Only two sections ({layout}).")
        };
        r.add(
            "warn",
            "two_section_arrangement",
            None,
            &[],
            detail,
            "Add a third section with a different set of parts, e.g. a breakdown with the drums out, a verse without the melody, or an outro stripped to one or two parts. Shorten clips with edit_clips (split, then delete) so each part plays only its sections.",
            json!({"sections":2}),
        );
    }
    let first = mix.iter().position(|&m| m != 0);
    let last = mix.iter().rposition(|&m| m != 0);
    if let (Some(a), Some(b)) = (first, last) {
        let gaps = (a..=b)
            .filter(|&i| mix[i] == 0)
            .map(|i| grid.number(i))
            .collect::<Vec<_>>();
        if !gaps.is_empty() {
            r.add(
                "info",
                "silent_bars",
                None,
                &gaps,
                format!(
                    "{} bar(s) inside the song are completely silent.",
                    gaps.len()
                ),
                "Fine for a deliberate stop; otherwise extend or loop the surrounding clips.",
                Value::Null,
            );
        }
    }
}

fn lint_missing_parts(r: &mut Report, parts: &[Part]) {
    if parts.is_empty() {
        return;
    }
    let has = |role| parts.iter().any(|p| p.role == role && !p.events.is_empty());
    let audio_only = parts.iter().any(|p| p.events.is_empty());
    if audio_only {
        // Audio clips may already carry drums, bass or chords.
        return;
    }
    for (role, message, fix) in [
        (
            Role::Drums,
            "No drum part was found.",
            "Create a track with plugin \"drums\" and write a pattern with upsert_drum_pattern.",
        ),
        (
            Role::Bass,
            "No bass part was found (no track mostly below C3 or named bass/808).",
            "Add a bass or 808 line that follows the kick, e.g. fm-keys preset \"Sub Bass\".",
        ),
        (
            Role::Melodic,
            "No chords or melody were found.",
            "Add chords or a melodic hook in the key, e.g. fm-keys \"Classic EP\" or a gm-player instrument.",
        ),
    ] {
        if !has(role) {
            r.add(
                "info",
                "missing_part",
                None,
                &[],
                message.into(),
                fix,
                json!({"role":role.label()}),
            );
        }
    }
}

fn audible_routes_changed(before: &Project, after: &Project) -> bool {
    // The score consumes possible paths, not the level of an already-open gain.
    // Crossing zero, automation edits, or a bus gaining/losing its last active
    // insert can change those paths; unrelated gain trims need no graph work.
    if before.tracks.len() == after.tracks.len()
        && before.master_effects.iter().any(|fx| !fx.bypassed)
            == after.master_effects.iter().any(|fx| !fx.bypassed)
        && (before.master_volume > 0.) == (after.master_volume > 0.)
        && before.master_volume_automation == after.master_volume_automation
        && before.tracks.iter().zip(&after.tracks).all(|(a, b)| {
            a.id == b.id
                && a.solo == b.solo
                && holds_bus_input(a) == holds_bus_input(b)
                && a.routing() == b.routing()
                && a.vca == b.vca
                && (a.volume > 0.) == (b.volume > 0.)
                && a.volume_automation == b.volume_automation
                && a.send_automation == b.send_automation
        })
    {
        return false;
    }
    let mask = |p: &Project| {
        let Ok((grid, _)) = window(p, &Map::new()) else {
            return HashSet::new();
        };
        score_audience(p, &grid)
    };
    mask(before) != mask(after)
}

/// Everything `beat_report` reads: the music (see [`music_changed`]), section
/// markers, audible routing, and which effects sidechain from where.
/// Pure level/pan/plug-in tweaks that leave the audible set unchanged
/// do not require a new score report.
pub(super) fn beat_inputs_changed(before: &Project, after: &Project) -> bool {
    let sidechains = |t: &Track| {
        t.clap_effects
            .iter()
            .filter(|fx| !fx.bypassed)
            .filter_map(|fx| fx.sidechain_track_id)
            .collect::<Vec<_>>()
    };
    music_changed(before, after)
        || before.markers != after.markers
        || before
            .tracks
            .iter()
            .zip(&after.tracks)
            .any(|(a, b)| sidechains(a) != sidechains(b))
}

/// The music itself: bar layout, each track's name, clips, mute/freeze
/// state and instrument, and which parts can reach the Master.
pub(super) fn music_changed(before: &Project, after: &Project) -> bool {
    fn plugin_state<'a>(t: &'a Track, id: &str) -> Option<(bool, &'a [u8])> {
        t.clap_instrument
            .as_ref()
            .filter(|i| i.plugin_id == id)
            .map(|i| (i.bypassed, i.state_blob.as_ref()))
    }
    before.tracks.len() != after.tracks.len()
        || before.transport.time_signature != after.transport.time_signature
        || before.signature_points != after.signature_points
        || before.tracks.iter().zip(&after.tracks).any(|(a, b)| {
            a.id != b.id
                || a.name != b.name
                || a.folder != b.folder
                || a.muted != b.muted
                || plugin_state(a, DRUM_RACK_ID) != plugin_state(b, DRUM_RACK_ID)
                || ((plugin_state(a, daw_plugins::SAMPLER_ID)
                    != plugin_state(b, daw_plugins::SAMPLER_ID)
                    || a.note_fx != b.note_fx
                    || a.modulators != b.modulators
                    || a.param_automation != b.param_automation
                    || a.midi_output_channel != b.midi_output_channel
                    || a.clap_instrument
                        .as_ref()
                        .filter(|i| i.plugin_id == daw_plugins::GM_PLAYER_ID)
                        .map(|i| &i.state_blob)
                        != b.clap_instrument
                            .as_ref()
                            .filter(|i| i.plugin_id == daw_plugins::GM_PLAYER_ID)
                            .map(|i| &i.state_blob))
                    && crate::plugins::is_drum_track(a) != crate::plugins::is_drum_track(b))
                || a.is_frozen() != b.is_frozen()
                || a.clips != b.clips
                || a.audio_clips != b.audio_clips
                || a.clap_instrument.as_ref().map(|c| &c.plugin_id)
                    != b.clap_instrument.as_ref().map(|c| &c.plugin_id)
        })
        || audible_routes_changed(before, after)
}

/// Compact before/after lint delta for a staged preview, so a model sees what
/// its proposal fixed and broke without a separate call. `None` when the
/// preview does not touch anything the report reads.
pub(super) fn preview_check(before: &Project, after: &Project) -> Option<Value> {
    if !beat_inputs_changed(before, after) {
        return None;
    }
    let args = Map::new();
    let old = full_report(before, &args).ok()?;
    let new = full_report(after, &args).ok()?;
    let (introduced, added, introduced_codes) = warning_diff(&new, &old);
    let (resolved, removed, resolved_codes) = warning_diff(&old, &new);
    let next = if new["partial"] == true {
        new["verdict"].as_str()?
    } else if old["partial"] == true {
        "Previous check was partial. Verify changes with beat_report in shorter windows."
    } else if new["warnings"] == 0 {
        "No beat_report warnings after this change."
    } else {
        "Run beat_report for bars and fixes."
    };
    Some(json!({
        "coverage":if old["partial"]==true || new["partial"]==true {"partial"}else{"complete"},
        "window_before":old["window"],"window_after":new["window"],
        "introduced_codes":introduced_codes,"resolved_codes":resolved_codes,
        "warnings_before":old["warnings"],"warnings_after":new["warnings"],
        "partial_before":old["partial"],"partial_after":new["partial"],
        "introduced":introduced,"resolved":resolved,
        "introduced_total":added,"resolved_total":removed,"next":next,
    }))
}

// A loop is identified by its span. For aggregate findings, only show the
// bars that changed, even when both versions have the same warning count.
fn warning_diff(
    report: &Value,
    other: &Value,
) -> (Vec<Value>, usize, std::collections::BTreeSet<String>) {
    fn warnings(r: &Value) -> impl Iterator<Item = &Value> {
        r["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["severity"] == "warn")
    }
    fn key(f: &Value) -> (&Value, &Value, &Value, &Value, &Value) {
        (
            &f["code"],
            &f["track_id"],
            &f["range"],
            &f["lane"],
            &f["role"],
        )
    }
    let existing: HashMap<_, _> = warnings(other).map(|f| (key(f), f)).collect();
    let mut rows = Vec::new();
    let mut count = 0;
    let mut codes = std::collections::BTreeSet::new();
    for f in warnings(report) {
        let mut row = f.clone();
        if let Some(previous) = existing.get(&key(f)) {
            let Some(bars) = row.get_mut("bars").and_then(Value::as_array_mut) else {
                continue;
            };
            let seen: HashSet<_> = previous["bars"].as_array().into_iter().flatten().collect();
            bars.retain(|bar| !seen.contains(bar));
            if bars.is_empty() {
                continue;
            }
        }
        count += 1;
        if let Some(code) = f["code"].as_str() {
            codes.insert(code.to_owned());
        }
        if rows.len() < 5 {
            limit_bars(&mut row);
            if let Some(fields) = row.as_object_mut() {
                fields.remove("fix");
                fields.remove("severity");
            }
            rows.push(row);
        }
    }
    (rows, count, codes)
}

/// Where drum hits land in each bar of the song, for genre checks.
pub(super) struct DrumOnsets {
    /// Length in ticks of each bar of the song, from bar 1.
    pub bar_lengths: Vec<u64>,
    /// (drum class, bar index, tick inside the bar), in time order per class.
    pub hits: Vec<(&'static str, usize, u64)>,
}

/// Drum onsets of potentially audible drum parts across the whole song.
pub(super) fn drum_onsets(p: &Project) -> DrumOnsets {
    let (grid, _) = window(p, &Map::new()).unwrap_or((
        Grid {
            first: 0,
            starts: vec![0],
        },
        false,
    ));
    let mut budget = EventBudget::default();
    let mut hits = Vec::new();
    let audience = score_audience(p, &grid);
    for t in p
        .tracks
        .iter()
        .filter(|t| !t.is_frozen() && audience.contains(&t.id))
    {
        for part in collect(t, &grid, &mut budget) {
            if part.role != Role::Drums {
                continue;
            }
            for e in &part.events {
                if !e.attack {
                    continue;
                }
                let bar = grid.index(e.start);
                hits.push((e.drum(), bar, e.start - grid.starts[bar]));
            }
        }
    }
    hits.sort_by_key(|&(class, bar, at)| (class, bar, at));
    DrumOnsets {
        bar_lengths: grid.starts.windows(2).map(|w| w[1] - w[0]).collect(),
        hits,
    }
}

/// One potentially audible part of the song, for arrangement and melody checks.
pub(super) struct PartShape {
    pub name: String,
    /// "drums", "bass" or "melodic".
    pub role: &'static str,
    /// Per-bar content fingerprint from bar 1, 0 where the part is silent.
    pub bars: Vec<u64>,
    /// Highest pitch at each onset, in time order.
    pub top_line: Vec<u8>,
    /// Pitch-bend points in the part's unmuted clips.
    pub bends: usize,
    /// Note time per pitch class (C = 0), in ticks.
    pub pitch_time: [u64; 12],
    /// Lowest pitch at the part's first onset.
    pub first_low: Option<u8>,
    /// Lowest pitch at the first onset of each bar from bar 1.
    pub bar_low: Vec<Option<u8>>,
}

/// Every potentially audible, unfrozen part across the whole song.
pub(super) fn song_shape(p: &Project) -> Vec<PartShape> {
    let Ok((grid, _)) = window(p, &Map::new()) else {
        return Vec::new();
    };
    let mut budget = EventBudget::default();
    let mut shapes = Vec::new();
    let audience = score_audience(p, &grid);
    for t in p
        .tracks
        .iter()
        .filter(|t| !t.is_frozen() && audience.contains(&t.id))
    {
        for part in collect(t, &grid, &mut budget) {
            if part.bars.iter().all(|&b| b == 0) {
                continue;
            }
            let mut onsets: BTreeMap<u64, u8> = BTreeMap::new();
            let mut pitch_time = [0u64; 12];
            let mut first: Option<(u64, u8)> = None;
            let mut bar_first: Vec<Option<(u64, u8)>> = vec![None; grid.count()];
            for e in &part.events {
                let top = onsets.entry(e.start).or_insert(e.pitch);
                *top = (*top).max(e.pitch);
                pitch_time[usize::from(e.pitch % 12)] += e.end.saturating_sub(e.start).max(1);
                let earlier = |f: Option<(u64, u8)>| {
                    f.is_none_or(|(at, low)| e.start < at || (e.start == at && e.pitch < low))
                };
                if earlier(first) {
                    first = Some((e.start, e.pitch));
                }
                if let Some(slot) = bar_first.get_mut(grid.index(e.start))
                    && earlier(*slot)
                {
                    *slot = Some((e.start, e.pitch));
                }
            }
            shapes.push(PartShape {
                name: t.name.clone(),
                role: part.role.label(),
                bars: part.bars.clone(),
                top_line: onsets.into_values().collect(),
                bends: t
                    .clips
                    .iter()
                    .filter(|c| !c.muted)
                    .flat_map(|c| &c.control_events)
                    .filter(|e| e.kind == daw_core::MidiControlKind::PitchBend)
                    .count(),
                pitch_time,
                first_low: first.map(|(_, pitch)| pitch),
                bar_low: bar_first
                    .iter()
                    .map(|f| f.map(|(_, pitch)| pitch))
                    .collect(),
            });
        }
    }
    shapes
}

pub(super) struct RackPitches {
    chokes: [u8; daw_plugins::PAD_COUNT],
    open_hats: [bool; daw_plugins::PAD_COUNT],
    pub mapped: [Option<u8>; daw_plugins::PAD_COUNT],
    pub(super) classes: [Option<&'static str>; daw_plugins::PAD_COUNT],
    pub muted: [bool; daw_plugins::PAD_COUNT],
    pub empty: [bool; daw_plugins::PAD_COUNT],
    pub(super) is_rack: bool,
}
pub(super) fn rack_pitches(t: &Track) -> RackPitches {
    // Sampler addresses are not sounding notes. Respect an explicitly named
    // pitch ("Ab1", "G1 to G2 lift"); don't read model numbers like "808" as keys.
    // Mixed racks retain a separate percussion part for unlabeled drum pads.
    let mut mapped = [None; daw_plugins::PAD_COUNT];
    let mut classes = [None; daw_plugins::PAD_COUNT];
    let mut chokes = [0; daw_plugins::PAD_COUNT];
    let mut open_hats = [false; daw_plugins::PAD_COUNT];
    let mut muted = [false; daw_plugins::PAD_COUNT];
    let mut empty = [false; daw_plugins::PAD_COUNT];
    let mut is_rack = false;
    if let Some(cfg) = t
        .clap_instrument
        .as_ref()
        .filter(|c| c.plugin_id == DRUM_RACK_ID)
    {
        let (metas, referenced) =
            daw_engine::sample_refs::pad_metas_with_references(&cfg.state_blob);
        is_rack = !cfg.bypassed;
        // Old whole-file references may have no stored frame count. They
        // still point to source audio: don't confuse an unmeasured sample
        // with an explicitly empty/cleared pad (no reference, no PCM).
        let solo = metas.iter().any(|m| m.solo);
        let hat_track = t
            .name
            .to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| matches!(w, "hat" | "hats" | "hihat" | "hihats"));
        for (i, m) in metas.iter().enumerate() {
            chokes[i] = m.choke_group;
            let n = m.name.to_ascii_lowercase();
            open_hats[i] = (n.contains("open") && (n.contains("hat") || hat_track))
                || ((n.is_empty() || hat_track && !n.contains("closed"))
                    && i + usize::from(daw_plugins::RACK_BASE_KEY) == 46);
            muted[i] = m.muted || solo && !m.solo;
            empty[i] = is_rack && m.frame_count == 0 && !referenced[i];
            if m.name.is_empty() {
                continue;
            } // unlabelled pads retain the kit's GM fallback
            let mut words = m
                .name
                .split(|c: char| c.is_whitespace() || matches!(c, '_' | '.' | '(' | ')'));
            let pitch = |s: &str| {
                (s.len() <= 7
                    && matches!(
                        s.as_bytes().first().map(u8::to_ascii_uppercase),
                        Some(b'A'..=b'G')
                    ))
                .then(|| parse_pitch(&json!(s)).ok())
                .flatten()
            };
            let label = m.name.to_ascii_lowercase();
            let track = t.name.to_ascii_lowercase();
            let drum = |text: &str| {
                [
                    "kick", "snare", "clap", "rim", "hat", "cymbal", "crash", "ride", "tom",
                ]
                .into_iter()
                .find_map(|word| {
                    text.split(|c: char| !c.is_alphanumeric())
                        .any(|t| t == word || t.strip_suffix('s') == Some(word))
                        .then_some(match word {
                            "rim" | "snare" => "snare",
                            "hat" => "hats",
                            "ride" | "crash" | "cymbal" => "cymbals",
                            "tom" => "toms",
                            "kick" => "kick",
                            _ => "clap",
                        })
                })
            };
            // A leading note is an explicit *sounding* pitch. File-stem root hints
            // elsewhere (e.g. "Iron motor G1") use the pad's playback transpose.
            mapped[i] = words.next().and_then(pitch).or_else(|| {
                if drum(&label).is_some() {
                    return None;
                }
                let root = words.find_map(pitch)?;
                Some(
                    (f32::from(root) + m.pitch_semitones)
                        .round()
                        .clamp(0., 127.) as u8,
                )
            });
            classes[i] = Some(
                drum(&label)
                    .or_else(|| drum(&track))
                    .unwrap_or("percussion"),
            );
        }
    }
    RackPitches {
        mapped,
        chokes,
        open_hats,
        classes,
        muted,
        empty,
        is_rack,
    }
}
