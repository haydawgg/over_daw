//! Generate one reversible performance from an immutable score. No live DSP changes.
use super::*;
use daw_core::{Clip, MidiNote, SignatureMap, TempoMap};
use std::collections::BTreeSet;

pub(crate) fn schema(ensemble: bool) -> Value {
    let id = json!({"type":"integer","minimum":1});
    let amount = json!({"type":"number","minimum":0,"maximum":1});
    let follow = json!({"type":"object","required":["track","clip_id","behavior"],"properties":{
        "track":id,"clip_id":id,"pitch":{"type":"integer","minimum":0,"maximum":127},
        "behavior":{"type":"string","enum":["lock","leave_space","complement"]},
        "strength":amount,"window_ms":{"type":"number","minimum":1,"maximum":150,"default":35}
    }});
    let mut required = vec!["track", "clip_id", "role"];
    if ensemble {
        required.push("follow");
    }
    let part = json!({"type":"object","required":required,"properties":{
        "track":id,"clip_id":id,
        "role":{"type":"string","enum":["drums","bass","keys","guitar","strings","synth"]},
        "note_ids":{"type":"array","minItems":1,"maxItems":512,"items":id},
        "articulation":{"type":"string","enum":["preserve","short","connected","strum"]},
        "follow":follow
    }});
    let mut props = json!({"parts":{"type":"array","minItems":1,"maxItems":16,"items":part},"intensity":amount});
    if !ensemble {
        props["feel"] = json!({"type":"string","enum":["laid_back","driving","tight"]});
        props["swing"] = json!({"type":"number","minimum":0.5,"maximum":0.7});
        props["phrase_bars"] = json!({"type":"integer","minimum":1,"maximum":16});
        props["seed"] = json!({"type":"integer","minimum":0,"maximum":4294967295u64});
    }
    props
}

struct Feel {
    tempo: TempoMap,
    meter: SignatureMap,
    style: String,
    amount: f64,
    swing: Option<f64>,
    phrase: u64,
    seed: u64,
}

impl Feel {
    fn shift(&self, at: u64, ms: f64) -> u64 {
        self.tempo
            .seconds_to_tick((self.tempo.tick_to_seconds(at) + ms / 1000.).max(0.))
    }
    // All players share a bar contour. Do not independently jitter chord voices.
    fn shape(&self, role: &str, at: u64, velocity: u8, can_swing: bool) -> (u64, u8) {
        if self.style == "ensemble" || role == "kick" || self.amount == 0. {
            return (at, velocity);
        }
        let bar = self.meter.bar_index(at);
        let local = at - self.meter.bar_tick(bar);
        let phrase_pos = (bar % self.phrase) as f64 / self.phrase as f64;
        let breath = (std::f64::consts::TAU * (phrase_pos + (self.seed % 997) as f64 / 997.)).sin();
        let laid = self.style == "laid_back";
        let ms = match (role, laid) {
            ("snare" | "clap", true) => 15.,
            ("snare" | "clap", false) => -5.,
            ("hats", true) => -3.,
            ("hats", false) => -8.,
            ("bass", true) => 8.,
            ("bass", false) => -3.,
            ("keys", true) => 12.,
            ("strings", true) => 10.,
            (_, true) => 5.,
            (_, false) => -2.,
        };
        let late = can_swing && local % 480 == 240;
        let swing = if late {
            (self.swing.unwrap_or(0.5) - 0.5) * 480.
        } else {
            0.
        };
        let tight = self.style == "tight";
        let next = if tight {
            // Only tighten small deviations, preserving triplets and displaced attacks.
            let residual = (local % 240) as i64;
            let correction = if residual > 120 {
                240 - residual
            } else {
                -residual
            };
            let delta = if correction.abs() <= 32 {
                correction as f64 + swing
            } else {
                0.
            };
            at.saturating_add_signed((delta * self.amount).round() as i64)
        } else {
            self.shift(at, (ms + breath * 1.8) * self.amount)
                .saturating_add((swing * self.amount).round() as u64)
        };
        let weight = match role {
            "hats" => 0.11,
            "bass" => 0.04,
            "strings" => 0.07,
            _ => 0.055,
        };
        let accent = if local.is_multiple_of(960) {
            0.5
        } else {
            -0.65
        };
        let factor = if tight {
            1.
        } else {
            1. + weight * (accent + breath * 0.45) * self.amount
        };
        (
            next,
            (f64::from(velocity) * factor).round().clamp(1., 127.) as u8,
        )
    }
}

// Sample names can identify a kick even when it isn't mapped to GM pitch 36.
// Leave pitched, muted and empty rack pads alone.
struct DrumMap {
    rack: beat_report::RackPitches,
    sampled: Option<&'static str>,
}
impl DrumMap {
    fn new(track: &Track) -> Self {
        Self {
            rack: beat_report::rack_pitches(track),
            sampled: crate::plugins::sampled_drum_class(track),
        }
    }

    fn class(&self, pitch: u8) -> Option<&'static str> {
        if self.rack.is_rack {
            let i = usize::from(pitch.checked_sub(RACK_BASE_KEY)?);
            if *self.rack.empty.get(i)? || self.rack.muted[i] || self.rack.mapped[i].is_some() {
                return None;
            }
            if let Some(class) = self.rack.classes[i] {
                return Some(class);
            }
        }
        Some(
            self.sampled
                .unwrap_or_else(|| beat_report::drum_class(pitch)),
        )
    }
}

fn pattern(f: &Feel, c: &Clip, pat: &mut Pattern, drums: &DrumMap) -> Result<usize, String> {
    if !c.pattern_in_sync()
        || !pat.chain.is_empty()
        || !c.length_ticks.is_multiple_of(pat.duration())
        || c.editable_midi_ticks() != pat.duration()
    {
        return Err("Use a synchronized single-variation pattern with complete cycles".into());
    }
    let mut changed = 0;
    let bank = pat.solo;
    for lane in 0..16u8 {
        let Some(role) = drums.class(PITCHES[lane as usize]) else {
            continue;
        };
        let grid = pat.grid(lane);
        let width = grid.ticks();
        for step in 0..pat.lane_loop(lane) {
            let Some(old) = pat.hit(bank, lane, step) else {
                continue;
            };
            if old.accent || role == "kick" || old.chance == 0 {
                continue;
            }
            let base = c.start_tick + u64::from(step) * width;
            let at = base.saturating_add_signed(i64::from(old.nudge));
            let swing =
                grid.swings() && width == 240 && pat.swing[lane as usize] == 0 && old.nudge == 0;
            let (next, velocity) = f.shape(role, at, old.velocity, swing);
            let range = pat.lane_nudge_range(lane, step);
            let delta = (next as i128 - base as i128)
                .clamp(i128::from(*range.start()), i128::from(*range.end()));
            let hit = Hit {
                velocity,
                nudge: delta as i16,
                ..old
            };
            if hit != old {
                pat.set(bank, lane, step, Some(hit));
                changed += 1;
            }
        }
    }
    Ok(changed)
}

struct Leader {
    times: Vec<u64>,
    behavior: String,
    strength: f64,
    window: f64,
}
impl Leader {
    fn collect(p: &Project, c: &Clip, follow: &Value) -> Result<Self, String> {
        let source = p
            .clip(
                follow["track"].as_u64().unwrap(),
                follow["clip_id"].as_u64().unwrap(),
            )
            .filter(|s| !s.muted)
            .ok_or("Select an unmuted leader clip")?;
        let pitch = follow["pitch"].as_u64();
        let start = c
            .start_tick
            .saturating_sub(3840)
            .saturating_sub(source.start_tick);
        let end = c
            .start_tick
            .saturating_add(c.length_ticks)
            .saturating_add(3840)
            .saturating_sub(source.start_tick);
        let mut times = Vec::new();
        for (i, (n, t, _)) in source.note_occurrences_in(start, end).enumerate() {
            if i >= 16384 {
                return Err("Choose a shorter leader passage".into());
            }
            if pitch.is_none_or(|v| v == u64::from(n.pitch)) {
                times.push(source.start_tick + t);
            }
        }
        times.sort_unstable();
        if times.is_empty() {
            return Err("No nearby leader attacks matched".into());
        }
        Ok(Self {
            times,
            behavior: follow["behavior"].as_str().unwrap().to_owned(),
            strength: follow["strength"].as_f64().unwrap_or(0.65),
            window: follow["window_ms"].as_f64().unwrap_or(35.),
        })
    }

    fn respond(&self, f: &Feel, at: u64, n: &mut MidiNote) -> u64 {
        let k = self.strength * f.amount;
        let i = self.times.partition_point(|&t| t < at);
        if self.behavior == "leave_space" {
            if let Some(&next) = self.times.get(self.times.partition_point(|&t| t <= at)) {
                let gate = f.shift(next, -self.window).saturating_sub(at);
                if gate >= 30 && gate < n.duration_ticks {
                    n.duration_ticks -= ((n.duration_ticks - gate) as f64 * k).round() as u64;
                }
            }
            return at;
        }
        let gap = |t| 1000. * (f.tempo.tick_to_seconds(t) - f.tempo.tick_to_seconds(at));
        let nearest = self.times[i.saturating_sub(1)..(i + 1).min(self.times.len())]
            .iter()
            .map(|&t| gap(t))
            .min_by(|a, b| a.abs().total_cmp(&b.abs()))
            .unwrap();
        if nearest.abs() <= self.window {
            if self.behavior == "lock" {
                return f.shift(at, nearest * k);
            }
            n.velocity = (f64::from(n.velocity) * (1. - 0.35 * k)).round().max(1.) as u8;
        }
        at
    }
}

fn notes(
    f: &Feel,
    c: &Clip,
    part: &Value,
    leader: Option<Leader>,
    drums: Option<&DrumMap>,
) -> Result<(Vec<MidiNote>, usize), String> {
    if c.looped || c.notes.len() > 4096 {
        return Err("Choose an unlooped MIDI clip of at most 4096 notes".into());
    }
    let role = part["role"].as_str().unwrap();
    let art = part["articulation"].as_str().unwrap_or("preserve");
    let ids: BTreeSet<_> = part["note_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    if !ids.is_empty() && c.notes.iter().filter(|n| ids.contains(&n.id)).count() != ids.len() {
        return Err("Unknown target note ID".into());
    }
    // Keep one proposal per source note so articulation sees the actual final
    // attacks, including notes left at their original onset by the boundary,
    // role or note-ID filter.
    let mut proposed = c.notes.to_vec();
    let mut to_connect = Vec::new();
    let mut held = 0;
    let mut starts: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    if art == "strum" {
        for n in &c.notes {
            starts.entry(n.start_tick).or_default().push(n.pitch);
        }
    }
    for (i, old) in c.notes.iter().enumerate() {
        if !ids.is_empty() && !ids.contains(&old.id) {
            continue;
        }
        let mut n = *old;
        let voice = if let Some(map) = drums {
            let Some(class) = map.class(n.pitch) else {
                continue;
            };
            class
        } else {
            role
        };
        if voice == "kick" {
            continue;
        }
        if n.start_tick.saturating_add(n.duration_ticks) > c.length_ticks {
            held += 1;
            continue;
        }
        let at = c.start_tick + n.start_tick;
        let (mut next, v) = f.shape(voice, at, n.velocity, true);
        n.velocity = v;
        if let Some(l) = &leader {
            next = l.respond(f, next, &mut n);
        }
        match art {
            "short" => {
                n.duration_ticks = ((n.duration_ticks as f64) * (1. - 0.4 * f.amount))
                    .round()
                    .max(1.) as u64
            }
            "strum" => {
                let rank = starts[&old.start_tick]
                    .iter()
                    .filter(|&&pitch| pitch < old.pitch)
                    .count()
                    .min(8);
                next = f.shift(next, rank as f64 * 7. * f.amount);
            }
            _ => (),
        }
        if next < c.start_tick
            || (next - c.start_tick).saturating_add(n.duration_ticks) > c.length_ticks
        {
            held += 1;
            continue;
        }
        n.start_tick = next - c.start_tick;
        proposed[i] = n;
        if art == "connected" {
            to_connect.push(i);
        }
    }
    if !to_connect.is_empty() {
        let onsets: BTreeSet<_> = proposed
            .iter()
            .map(|n| n.start_tick)
            .filter(|&at| at < c.length_ticks)
            .collect();
        for i in to_connect {
            let n = &mut proposed[i];
            if let Some(&next) = onsets.range((n.start_tick + 1)..).next() {
                let gap = next.saturating_sub(n.end_tick());
                if gap <= 240 {
                    n.duration_ticks += (gap as f64 * f.amount).round() as u64;
                }
            }
        }
    }
    // Existing same-key overlaps are legal (recorded layers and retriggers).
    // A shorter, nested note can hide an older, longer release from a
    // neighbour-only check. Compare against every originally clear gate
    // without a quadratic scan of the clip. Some devices share channels.
    let gates = c
        .notes
        .iter()
        .zip(&proposed)
        .map(|(old, new)| GateEdit {
            pitch: old.pitch,
            start: old.start_tick,
            end: old.end_tick(),
            new_start: new.start_tick,
            new_end: new.end_tick(),
        })
        .collect();
    check_gate_order(gates)?;
    let edits = proposed
        .into_iter()
        .zip(&c.notes)
        .filter_map(|(new, old)| (new != *old).then_some(new))
        .collect();
    Ok((edits, held))
}

// A sequencer track shares voices across its placements. A check inside
// `notes` can't see a pickup held in another clip or a linked phrase on a
// different track. Check the actual propagated, bounded playback windows.
#[derive(Clone, Copy)]
struct GateEdit {
    pitch: u8,
    start: u64,
    end: u64,
    new_start: u64,
    new_end: u64,
}

fn check_gate_order(mut gates: Vec<GateEdit>) -> Result<(), String> {
    // Check every originally clear gate, not only the previous attack.
    // Equal old starts do not impose an arbitrary ordering on a unison.
    gates.sort_unstable_by_key(|g| (g.pitch, g.start, g.new_start));
    for key in gates.chunk_by(|a, b| a.pitch == b.pitch) {
        if key.len() < 2 {
            continue;
        }
        let mut releases = key.to_vec();
        releases.sort_unstable_by_key(|g| g.end);
        let mut releases = releases.into_iter().peekable();
        let (mut last_start, mut max_end) = (0, 0);
        for g in key {
            while let Some(prior) = releases.next_if(|p| p.end <= g.start) {
                max_end = max_end.max(prior.new_end);
            }
            if g.new_start < last_start || g.new_start < max_end {
                return Err("That timing would cross or overlap repeated pitches on the same track. Try less intensity or shorten the neighbouring gate.".into());
            }
            last_start = g.new_start;
        }
    }
    Ok(())
}

type TimedGate = (u8, u64, u64);

fn gates(c: &Clip, owners: &[u8; 128], remaining: usize) -> Result<Vec<TimedGate>, String> {
    let mut result: Vec<_> = c
        .iter_note_occurrences()
        .filter(|(n, _, _, _)| owners[usize::from(n.pitch)] > 1)
        .take(remaining + 1)
        .map(|(n, _, from, to)| {
            (
                n.pitch,
                c.start_tick.saturating_add(from),
                c.start_tick.saturating_add(to),
            )
        })
        .collect();
    if result.len() > remaining {
        return Err("Too many overlapping MIDI notes to verify this performance safely. Choose a shorter passage.".into());
    }
    result.sort_unstable();
    Ok(result)
}

fn check_track_overlaps(before: &Project, after: &Project) -> Result<(), String> {
    // Performance edits do not add, move, reorder or remove tracks/placements.
    for (old_track, track) in before.tracks.iter().zip(&after.tracks) {
        if track.clips.len() < 2 || daw_core::Shared::ptr_eq(old_track, track) {
            continue;
        }
        let mut clips: Vec<_> = old_track
            .clips
            .iter()
            .zip(&track.clips)
            .filter(|(_, c)| !c.muted && !c.notes.is_empty())
            .collect();
        clips.sort_unstable_by_key(|(_, c)| c.start_tick);
        let mut groups = clips.as_slice();
        while let Some((_, first)) = groups.first() {
            let mut end = first.start_tick.saturating_add(first.length_ticks);
            let mut count = 1;
            while let Some((_, c)) = groups.get(count) {
                if c.start_tick >= end {
                    break;
                }
                end = end.max(c.start_tick.saturating_add(c.length_ticks));
                count += 1;
            }
            let (group, rest) = groups.split_at(count);
            groups = rest;
            // A velocity-only pass never changes a gate conflict.
            if group.len() < 2
                || group.iter().all(|(a, b)| {
                    a.notes.len() == b.notes.len()
                        && a.notes.iter().zip(&b.notes).all(|(x, y)| {
                            (x.pitch, x.start_tick, x.duration_ticks)
                                == (y.pitch, y.start_tick, y.duration_ticks)
                        })
                })
            {
                continue;
            }
            let mut owners = [0u8; 128];
            for (a, b) in group {
                let mut present = [false; 128];
                for n in a.notes.iter().chain(&b.notes) {
                    present[usize::from(n.pitch)] = true;
                }
                for (count, seen) in owners.iter_mut().zip(present) {
                    *count = count.saturating_add(u8::from(seen));
                }
            }
            if owners.iter().all(|n| *n < 2) {
                continue;
            }
            let mut pairs = Vec::new();
            for &(a, b) in group {
                // Compare bounded playback occurrences, not hidden source
                // notes, including partial and looped placements.
                let left = daw_core::MAX_COMPILED_NOTE_EVENTS.saturating_sub(pairs.len());
                let old = gates(a, &owners, left)?;
                let new = gates(b, &owners, left)?;
                // Each voice's source order within a placement was checked
                // above. Steps may regenerate IDs; per-pitch ordering is stable.
                if old.len() != new.len() || old.iter().zip(&new).any(|(x, y)| x.0 != y.0) {
                    return Err("This timing changes which repeated pitches play in overlapping MIDI clips. Make the phrase independent or use a smaller adjustment.".into());
                }
                pairs.extend(old.into_iter().zip(new).map(
                    |((pitch, start, end), (_, new_start, new_end))| GateEdit {
                        pitch,
                        start,
                        end,
                        new_start,
                        new_end,
                    },
                ));
            }
            check_gate_order(pairs)?;
        }
    }
    Ok(())
}

pub(super) fn stage(
    host: &mut impl LiveHostBackend,
    tool: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    host.prepare_preview()?;
    let p = host.project();
    let f = Feel {
        tempo: p.tempo_map(),
        meter: p.signature_map(),
        style: args
            .get("feel")
            .and_then(Value::as_str)
            .unwrap_or("ensemble")
            .into(),
        amount: args.get("intensity").and_then(Value::as_f64).unwrap_or(1.),
        swing: args.get("swing").and_then(Value::as_f64),
        phrase: args.get("phrase_bars").and_then(Value::as_u64).unwrap_or(4),
        seed: args.get("seed").and_then(Value::as_u64).unwrap_or(0),
    };
    let parts = args["parts"].as_array().ok_or("Supply parts")?;
    let mut targets = BTreeMap::new();
    for part in parts {
        let key = (
            part["track"].as_u64().unwrap(),
            part["clip_id"].as_u64().unwrap(),
        );
        if targets.insert(key, part["role"].as_str()).is_some() {
            return Err("Use one part per target clip".into());
        }
    }
    let label = format!(
        "{EDIT_LABEL_PREFIX}Performance · {}",
        f.style.replace('_', " ")
    );
    let brief = preview::Brief {
        description: "Compare the pulse, accents and space between parts with Original. Pattern edits affect every repeat.".into(),
        ..Default::default()
    };
    preview::stage_checked(
        host,
        &[json!({"tool":tool,"args":args})],
        EditSync::SEQUENCE,
        label,
        true,
        (brief, check_track_overlaps),
        |p: &mut Project, focus: &mut Option<(u64, Option<u64>)>, _: &mut preview::Roles| {
            let mut rows = vec![];
            for part in parts {
                let t = part["track"].as_u64().unwrap();
                let id = part["clip_id"].as_u64().unwrap();
                let c = p.clip(t, id).ok_or("Target clip not found")?;
                if !p.track(t).is_some_and(|t| t.accepts_clips())
                    || c.muted
                    || c.offset_ticks != 0
                    || !c.trimmed_takes.is_empty()
                    || !c.takes.is_empty()
                    || !c.trimmed_notes.is_empty()
                {
                    return Err("Choose editable, unmuted, untrimmed clips without takes".into());
                }
                let track = p.track(t).unwrap();
                let drums = (part["role"] == "drums").then(|| DrumMap::new(track));
                if part.get("articulation").is_some_and(|a| a != "preserve")
                    && (drums.is_some()
                        || track.clap_instrument.as_ref().is_some_and(|cfg| {
                            !cfg.bypassed
                                && matches!(
                                    cfg.plugin_id.as_str(),
                                    DRUM_RACK_ID | daw_plugins::DRUMS_ID
                                )
                        }))
                {
                    return Err("Choose a pitched part for note articulation".into());
                }
                let (changed, held) = if let Some(mut pat) = c.pattern.clone() {
                    if part["role"] != "drums"
                        || part.get("note_ids").is_some()
                        || part.get("follow").is_some()
                        || part.get("articulation").is_some_and(|a| a != "preserve")
                    {
                        return Err("Patterns require role drums without note selection, following or articulation. Use them as leaders.".into());
                    }
                    let count = pattern(&f, c, &mut pat, drums.as_ref().unwrap())?;
                    if count > 0 && !p.update_pattern(t, id, *pat) {
                        return Err("Cannot update pattern".into());
                    }
                    (count, 0)
                } else {
                    let mut leader = None;
                    if let Some(a) = part.get("follow") {
                        let key = (a["track"].as_u64().unwrap(), a["clip_id"].as_u64().unwrap());
                        // Linked phrase propagation happens after staging the parts. A named
                        // guide can therefore change even if it is not itself a target.
                        let linked = p.linked_copies(key.1);
                        for (&target, &role) in &targets {
                            if target != key && !linked.contains(&target.1) {
                                continue;
                            }
                            // A kit may supply its fixed kick to a simultaneous bass edit.
                            // Use the edited track's drum map: linked placements can use
                            // different instruments, so the guide's map need not match.
                            let fixed = role == Some("drums")
                                && a["pitch"].as_u64().is_some_and(|pitch| {
                                    p.track(target.0).is_some_and(|tr| {
                                        DrumMap::new(tr).class(pitch as u8) == Some("kick")
                                    })
                                });
                            if !fixed || target == (t, id) {
                                return Err(if target == key {
                                    "Choose an unchanged leader or specify a fixed kick pitch on a separate drum part."
                                } else {
                                    "The guide would change through a linked phrase. Make the edited copy independent, or choose an unchanged guide."
                                }.into());
                            }
                        }
                        if a["behavior"] == "leave_space" && part["articulation"] == "connected" {
                            return Err("Connected gates conflict with leaving space".into());
                        }
                        leader = Some(Leader::collect(p, c, a)?);
                    }
                    let (edits, held) = notes(&f, c, part, leader, drums.as_ref())?;
                    let count = p.update_notes(t, id, &edits);
                    if count > 0 {
                        p.clip_mut(t, id)
                            .unwrap()
                            .notes
                            .sort_by_key(|n| (n.start_tick, n.pitch));
                    }
                    (count, held)
                };
                if changed > 0 {
                    *focus = Some((t, Some(id)));
                }
                rows.push(
                    json!({"track":t,"clip_id":id,"changed":changed,"held_at_boundary":held}),
                );
            }
            Ok(json!({"ok":true,"performance":rows,"feel":f.style}))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::tests::TestHost;

    #[test]
    fn groove_preserves_kicks_accents_and_step_grid_and_is_undoable() {
        let mut h = TestHost::default();
        let t = h.project.add_track("kit").unwrap();
        let c = h.project.add_pattern(t, 0).unwrap();
        let mut pat = Pattern::default();
        pat.set(0, 0, 0, Some(Hit::default()));
        pat.set(
            0,
            1,
            4,
            Some(Hit {
                nudge: 5,
                ..Default::default()
            }),
        );
        pat.set(
            0,
            1,
            12,
            Some(Hit {
                accent: true,
                ..Default::default()
            }),
        );
        pat.set_grid(2, daw_core::steps::StepGrid::SixteenthTriplet);
        pat.set(0, 2, 1, Some(Hit::default()));
        assert!(h.project.update_pattern(t, c, pat.clone()));
        let before = h.project.clone();
        let part = json!({"track":t,"clip_id":c,"role":"drums"});
        let result = call_tool(
            &mut h,
            "stage_performance",
            &json!({"feel":"laid_back","seed":12,"swing":0.6,"parts":[part]}),
        )
        .unwrap();
        assert_eq!(h.project, before);
        assert_eq!(result["performance"][0]["changed"], 2);
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":result["preview_id"]}),
        )
        .unwrap();
        let clip = h.project.clip(t, c).unwrap();
        assert!(clip.pattern_in_sync());
        let next = clip.pattern.as_ref().unwrap();
        assert_eq!(pat.hit(0, 0, 0), next.hit(0, 0, 0));
        assert_eq!(pat.hit(0, 1, 12), next.hit(0, 1, 12));
        assert!(next.hit(0, 1, 4).unwrap().nudge > 5);
        assert!(next.hit(0, 2, 1).unwrap().nudge < 0);
        call_tool(&mut h, "undo", &json!({})).unwrap();
        assert_eq!(h.project, before);
    }

    #[test]
    fn follow_uses_song_time_pitch_and_selection_and_rejects_invalid_part_atomically() {
        let mut h = TestHost::default();
        let t = h.project.add_track("drums").unwrap();
        let c = h.project.add_clip(t, "kit", 3840, 3840).unwrap();
        h.project.add_note(t, c, 36, 100, 0, 80).unwrap();
        h.project.add_note(t, c, 42, 100, 24, 80).unwrap();
        let b = h.project.add_track("bass").unwrap();
        let line = h.project.add_clip(b, "line", 3600, 3840).unwrap();
        let id = h.project.add_note(b, line, 40, 100, 264, 200).unwrap();
        h.project.add_note(b, line, 41, 100, 400, 180).unwrap();
        let part = json!({"track":b,"clip_id":line,"note_ids":[id],"role":"bass","follow":{"track":t,"clip_id":c,"pitch":36,"behavior":"lock","strength":0.5}});
        let before = h.project.clone();
        let trial = call_tool(&mut h, "stage_ensemble", &json!({"parts":[part]})).unwrap();
        assert!(call_tool(&mut h, "stage_ensemble", &json!({"parts":[part,part]})).is_err());
        assert!(
            call_tool(
                &mut h,
                "stage_ensemble",
                &json!({"parts":[{"track":b,"clip_id":line,"role":"bass"}]})
            )
            .is_err()
        );
        assert_eq!(h.project, before);
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":trial["preview_id"]}),
        )
        .unwrap();
        let notes = &h.project.clip(b, line).unwrap().notes;
        assert_eq!((notes[0].start_tick, notes[1].start_tick), (252, 400));
        assert_eq!(h.project.clip(t, c), before.clip(t, c));
    }

    #[test]
    fn release_and_complement_are_different_and_do_not_move_attacks() {
        let mut h = TestHost::default();
        let t = h.project.add_track("keys").unwrap();
        let lead = h.project.add_clip(t, "lead", 0, 3840).unwrap();
        h.project.add_note(t, lead, 69, 110, 960, 360).unwrap();
        let b = h.project.add_track("answer").unwrap();
        let clip = h.project.add_clip(b, "answer", 0, 3840).unwrap();
        h.project.add_note(b, clip, 45, 100, 0, 1200).unwrap();
        h.project.add_note(b, clip, 47, 100, 960, 160).unwrap();
        for behavior in ["leave_space", "complement"] {
            let part = json!({"track":b,"clip_id":clip,"role":"keys","follow":{"track":t,"clip_id":lead,"behavior":behavior,"strength":1.0}});
            let v = call_tool(&mut h, "stage_ensemble", &json!({"parts":[part]})).unwrap();
            call_tool(
                &mut h,
                "apply_preview",
                &json!({"preview_id":v["preview_id"]}),
            )
            .unwrap();
            let notes = &h.project.clip(b, clip).unwrap().notes;
            assert_eq!((notes[0].start_tick, notes[1].start_tick), (0, 960));
            assert_eq!(notes[0].duration_ticks < 960, behavior == "leave_space");
            assert_eq!(notes[1].velocity < 100, behavior == "complement");
            call_tool(&mut h, "undo", &json!({})).unwrap();
        }
    }

    #[test]
    fn connected_articulation_follows_the_final_sounding_attacks() {
        for last_pitch in [60, 67] {
            let mut host = TestHost::default();
            let track = host.project.add_track("reed").unwrap();
            let clip = host.project.add_clip(track, "breaths", 0, 3840).unwrap();
            let first = host.project.add_note(track, clip, 60, 94, 0, 800).unwrap();
            host.project
                .add_note(track, clip, last_pitch, 88, 982, 770)
                .unwrap();
            host.project
                .add_note(track, clip, 74, 79, 1898, 360)
                .unwrap();
            let mut part =
                json!({"track":track,"clip_id":clip,"role":"keys","articulation":"connected"});
            for selected in [true, false] {
                if selected {
                    part["note_ids"] = json!([first]);
                } else {
                    part.as_object_mut().unwrap().remove("note_ids");
                }
                let proposal = call_tool(
                    &mut host,
                    "stage_performance",
                    &json!({"feel":"tight","parts":[part]}),
                )
                .unwrap();
                call_tool(
                    &mut host,
                    "apply_preview",
                    &json!({"preview_id":proposal["preview_id"]}),
                )
                .unwrap();
                let notes = &host.project.clip(track, clip).unwrap().notes;
                assert_eq!(notes[0].end_tick(), notes[1].start_tick);
                if selected {
                    assert_eq!(notes[1].start_tick, 982); // Honor unselected attacks.
                    assert_eq!(notes[1].duration_ticks, 770);
                } else {
                    assert_eq!(notes[1].start_tick, 960); // Earlier attack.
                    assert_eq!(notes[1].end_tick(), notes[2].start_tick);
                    assert_eq!(notes[2].start_tick, 1920); // Later attack.
                }
                call_tool(&mut host, "undo", &json!({})).unwrap();
            }
        }
    }

    #[test]
    fn seeded_strum_is_repeatable_and_stays_inside_the_clip() {
        let mut h = TestHost::default();
        let t = h.project.add_track("guitar").unwrap();
        let c = h.project.add_clip(t, "chord", 3840, 3840).unwrap();
        for pitch in [55, 60, 64] {
            h.project.add_note(t, c, pitch, 92, 240, 360).unwrap();
        }
        h.project.add_note(t, c, 67, 82, 3600, 240).unwrap();
        let plan = json!({"feel":"laid_back","swing":0.6,"seed":54,"parts":[{"track":t,"clip_id":c,"role":"guitar","articulation":"strum"}]});
        let mut last = None;
        for _ in 0..2 {
            let result = call_tool(&mut h, "stage_performance", &plan).unwrap();
            assert_eq!(result["performance"][0]["held_at_boundary"], 1);
            call_tool(
                &mut h,
                "apply_preview",
                &json!({"preview_id":result["preview_id"]}),
            )
            .unwrap();
            let notes = &h.project.clip(t, c).unwrap().notes;
            assert!(
                notes[0].start_tick >= 288
                    && notes[0].start_tick < notes[1].start_tick
                    && notes[1].start_tick < notes[2].start_tick
            );
            assert_eq!(notes[3].start_tick, 3600);
            if let Some(expected) = last {
                assert_eq!(notes, &expected);
            }
            last = Some(notes.clone());
            call_tool(&mut h, "undo", &json!({})).unwrap();
        }
    }

    #[test]
    fn combined_kit_and_follower_use_fixed_kick_and_preserve_pickup() {
        let mut h = TestHost::default();
        let t = h.project.add_track("drums").unwrap();
        let c = h.project.add_pattern(t, 0).unwrap();
        let mut pat = Pattern::default();
        pat.set(0, 0, 4, Some(Hit::default()));
        pat.set(0, 1, 8, Some(Hit::default()));
        assert!(h.project.update_pattern(t, c, pat));
        let b = h.project.add_track("bass").unwrap();
        let line = h.project.add_clip(b, "answer", 0, 3840).unwrap();
        h.project.add_note(b, line, 47, 84, 720, 90).unwrap();
        let id = h.project.add_note(b, line, 40, 100, 976, 200).unwrap();
        let kit = json!({"track":t,"clip_id":c,"role":"drums"});
        let bass = json!({"track":b,"clip_id":line,"note_ids":[id],"role":"bass","articulation":"short",
            "follow":{"track":t,"clip_id":c,"pitch":36,"behavior":"lock","strength":1.0,"window_ms":50}});
        let result = call_tool(
            &mut h,
            "stage_performance",
            &json!({"feel":"laid_back","parts":[kit,bass]}),
        )
        .unwrap();
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":result["preview_id"]}),
        )
        .unwrap();
        let notes = &h.project.clip(b, line).unwrap().notes;
        assert_eq!((notes[0].start_tick, notes[0].duration_ticks), (720, 90));
        assert_eq!((notes[1].start_tick, notes[1].duration_ticks), (960, 120));
    }

    #[test]
    fn tight_protects_other_same_track_placements_and_linked_occurrences() {
        let mut h = TestHost::default();
        let t = h.project.add_track("Glass").unwrap();
        let solo = h.project.add_track("Parallel counterphrase").unwrap();
        let pickup = h.project.add_clip(t, "held pickup", 0, 3840).unwrap();
        h.project.add_note(t, pickup, 66, 86, 0, 974).unwrap();
        let answer = h.project.add_clip(t, "overdub", 720, 1920).unwrap();
        let n = h.project.add_note(t, answer, 66, 110, 260, 620).unwrap();
        let shadow = h.project.add_clip(solo, "same phrase", 720, 1920).unwrap();
        let copy = h.project.add_note(solo, shadow, 66, 110, 260, 620).unwrap();
        h.project.link_phrases(&[answer, shadow]).unwrap();
        let plan = |t, c, n, intensity| {
            json!({"feel":"tight","intensity":intensity,
            "parts":[{"track":t,"clip_id":c,"note_ids":[n],"role":"keys"}]})
        };
        let before = h.project.clone();
        for (track, clip, note) in [(t, answer, n), (solo, shadow, copy)] {
            assert!(
                call_tool(&mut h, "stage_performance", &plan(track, clip, note, 1.0))
                    .unwrap_err()
                    .contains("overlap")
            );
            assert_eq!(h.project, before);
        }
        let safe = call_tool(&mut h, "stage_performance", &plan(solo, shadow, copy, 0.3)).unwrap();
        assert!(safe["preview_id"].is_string());
        // A rejected second proposal must not discard the original safe one.
        assert!(call_tool(&mut h, "stage_performance", &plan(t, answer, n, 1.0)).is_err());
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":safe["preview_id"]}),
        )
        .unwrap();
        for (track, clip) in [(t, answer), (solo, shadow)] {
            assert_eq!(
                h.project.clip(track, clip).unwrap().notes[0].start_tick + 720,
                974
            );
        }
        call_tool(&mut h, "undo", &json!({})).unwrap();
        h.project.clip_mut(t, pickup).unwrap().muted = true;
        assert!(call_tool(&mut h, "stage_performance", &plan(solo, shadow, copy, 1.0)).is_ok());
    }

    #[test]
    fn cross_clip_check_uses_loop_visibility_and_the_final_combined_edits() {
        let mut h = TestHost::default();
        let t = h.project.add_track("Glass").unwrap();
        let a = h.project.add_clip(t, "pickup", 0, 970).unwrap();
        h.project.add_note(t, a, 66, 80, 0, 14).unwrap();
        {
            let c = h.project.clip_mut(t, a).unwrap();
            c.looped = true;
            c.loop_length_ticks = Some(480);
        }
        let b = h.project.add_clip(t, "answer", 720, 1920).unwrap();
        h.project.add_note(t, b, 66, 100, 260, 620).unwrap();
        let plan = json!({"feel":"tight","parts":[{"track":t,"clip_id":b,"role":"keys"}]});
        assert!(
            call_tool(&mut h, "stage_performance", &plan)
                .unwrap_err()
                .contains("overlap")
        );
        // The two whole cycles ending at 960 don't include the next attack.
        h.project.clip_mut(t, a).unwrap().length_ticks = 960;
        assert!(call_tool(&mut h, "stage_performance", &plan).is_ok());
        let c = h.project.clip_mut(t, a).unwrap();
        c.looped = false;
        c.length_ticks = 1200;
        c.notes[0].duration_ticks = 974;
        // A single combined proposal both shortens the pickup and moves
        // the answer to 960. It must not reject an intermediate overlap.
        let both = json!({"feel":"tight","parts":[
            {"track":t,"clip_id":b,"role":"keys"},
            {"track":t,"clip_id":a,"role":"keys","articulation":"short"}]});
        assert!(call_tool(&mut h, "stage_performance", &both).is_ok());
    }

    #[test]
    fn tight_cannot_move_a_new_attack_inside_a_nonadjacent_held_gate() {
        let mut h = TestHost::default();
        let t = h.project.add_track("Reed").unwrap();
        let c = h.project.add_clip(t, "Layered strikes", 0, 3840).unwrap();
        let outer = h.project.add_note(t, c, 46, 74, 0, 255).unwrap();
        h.project.add_note(t, c, 46, 50, 95, 80).unwrap();
        let last = h.project.add_note(t, c, 46, 106, 267, 733).unwrap();
        let args = json!({"feel":"tight","parts":[{"track":t,"clip_id":c,
            "role":"bass","note_ids":[last]}]});
        let before = h.project.clone();
        assert!(
            call_tool(&mut h, "stage_performance", &args)
                .unwrap_err()
                .contains("overlap")
        );
        assert_eq!(h.project, before);
        // The same pre-existing nesting is harmless when the old release
        // lands exactly on the tightened attack (a half-open gate).
        h.project
            .clip_mut(t, c)
            .unwrap()
            .notes
            .iter_mut()
            .find(|n| n.id == outer)
            .unwrap()
            .duration_ticks = 240;
        let p = call_tool(&mut h, "stage_performance", &args).unwrap();
        call_tool(
            &mut h,
            "apply_preview",
            &json!({"preview_id":p["preview_id"]}),
        )
        .unwrap();
        let notes = &h.project.clip(t, c).unwrap().notes;
        assert_eq!(
            notes
                .iter()
                .map(|n| (n.start_tick, n.duration_ticks))
                .collect::<Vec<_>>(),
            [(0, 240), (95, 80), (240, 733)]
        );
    }

    #[test]
    fn tight_rejects_new_overlaps_and_does_not_double_swing_triplets() {
        let mut h = TestHost::default();
        let t = h.project.add_track("piano").unwrap();
        let c = h.project.add_clip(t, "notes", 0, 3840).unwrap();
        h.project.add_note(t, c, 60, 90, 0, 250).unwrap();
        h.project.add_note(t, c, 60, 90, 260, 60).unwrap();
        let triplet = h.project.add_note(t, c, 70, 80, 320, 120).unwrap();
        let part = json!({"track":t,"clip_id":c,"role":"keys"});
        let original = h.project.clone();
        assert!(
            call_tool(
                &mut h,
                "stage_performance",
                &json!({"feel":"tight","parts":[part]})
            )
            .is_err()
        );
        let mut only = part;
        only["note_ids"] = json!([triplet]);
        let v = call_tool(
            &mut h,
            "stage_performance",
            &json!({"feel":"tight","swing":0.66,"parts":[only]}),
        )
        .unwrap();
        assert_eq!(v["staged"], false);
        assert_eq!(h.project, original);
    }
}
