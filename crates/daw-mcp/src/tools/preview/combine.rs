//! Compose resolved clips from verified previews. Never replay a source batch:
//! it may contain other edits or may already have been repaired.
use super::*;
use daw_core::{Clip, MidiNote};
use roles::{Origin, Tag};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiVoice {
    Melody,
    Bass,
    Chords,
}

mod harmony;
mod voices;

// Only whole notes inside the approved range can change. Leave held notes,
// hidden material and the original track's controllers in place.
fn in_range(n: &MidiNote, start: u64, len: u64, range: [u64; 2]) -> bool {
    n.start_tick < len
        && start.saturating_add(n.start_tick) >= range[0]
        && start.saturating_add(n.end_tick().min(len)) <= range[1]
}

fn intersects(c: &Clip, [start, end]: [u64; 2]) -> bool {
    !c.muted && c.start_tick < end && c.start_tick.saturating_add(c.length_ticks) > start
}

fn check_clip(c: &Clip) -> Result<(), String> {
    if c.looped || c.pattern.is_some() || !c.takes.is_empty() || !c.trimmed_takes.is_empty() {
        return Err(format!(
            "Split voices need plain MIDI. Use the whole track for looped clips, patterns or takes (clip #{}).",
            c.id
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Split {
    shared: std::collections::BTreeSet<u64>,
    pitch: Option<u8>,
    parts: BTreeMap<MidiVoice, char>,
    corrections: BTreeMap<(char, u64, u64), MidiVoice>,
}

// Auto assigns identical copies in ID order. Consume roles already
// claimed by the writer before distributing the remaining predictions.
fn fill_unisons(track: &Track, inferred: &voices::Assignment, tags: &mut HashMap<u64, Tag>) {
    let mut events = Vec::new();
    for c in &track.clips {
        for n in &c.notes {
            if inferred.contains_key(&n.id) {
                events.push((
                    c.start_tick + n.start_tick,
                    n.pitch,
                    n.channel,
                    n.velocity,
                    n.duration_ticks,
                    n.id,
                ));
            }
        }
    }
    events.sort_unstable();
    for group in events.chunk_by(|a, b| (a.0, a.1, a.2, a.3, a.4) == (b.0, b.1, b.2, b.3, b.4)) {
        if group.len() < 2 || !group.iter().any(|n| tags.contains_key(&n.5)) {
            continue;
        }
        let mut counts = [0usize; 3];
        for n in group {
            counts[inferred[&n.5] as usize] += 1;
        }
        for n in group {
            if let Some(t) = tags.get(&n.5) {
                let count = &mut counts[t.role as usize];
                *count = count.saturating_sub(1);
            }
        }
        for n in group {
            tags.entry(n.5).or_insert_with(|| {
                let role = [
                    inferred[&n.5],
                    MidiVoice::Melody,
                    MidiVoice::Bass,
                    MidiVoice::Chords,
                ]
                .into_iter()
                .find(|&v| counts[v as usize] > 0)
                .unwrap_or(inferred[&n.5]);
                counts[role as usize] = counts[role as usize].saturating_sub(1);
                Tag {
                    role,
                    origin: Origin::Auto,
                }
            });
        }
    }
}

impl Split {
    // Compare IDs AND data with the original. Fresh IDs alone can coincide
    // across independent proposals. Keep common backing once, in place.
    fn find_shared(
        &mut self,
        base: &Track,
        sources: &BTreeMap<char, Project>,
        range: [u64; 2],
    ) -> Result<(), String> {
        if self.pitch.is_some() || self.parts.len() < 2 {
            return Ok(());
        }
        let notes = |t: &Track| {
            t.clips
                .iter()
                .filter(|c| intersects(c, range))
                .flat_map(|c| {
                    c.notes
                        .iter()
                        .filter(move |n| in_range(n, c.start_tick, c.length_ticks, range))
                        .map(move |n| (n.id, (c.id, c.start_tick, c.length_ticks, *n)))
                })
                .collect::<HashMap<_, _>>()
        };
        let mut common = notes(base);
        for letter in self.parts.values() {
            let proposed = notes(sources[letter].track(base.id).ok_or(STALE)?);
            common.retain(|id, n| proposed.get(id) == Some(n));
        }
        self.shared = common.into_keys().collect();
        Ok(())
    }

    fn resolve(
        &self,
        track: &Track,
        letter: char,
        range: [u64; 2],
        roles: &Roles,
    ) -> Result<HashMap<u64, Tag>, String> {
        let mut tags = HashMap::new();
        let mut missing = false;
        for c in track.clips.iter().filter(|c| intersects(c, range)) {
            check_clip(c)?;
            for n in &c.notes {
                if self.shared.contains(&n.id) || !in_range(n, c.start_tick, c.length_ticks, range)
                {
                    continue;
                }
                let tag = if let Some(pitch) = self.pitch {
                    Some(Tag {
                        role: if n.pitch >= pitch {
                            MidiVoice::Melody
                        } else {
                            MidiVoice::Bass
                        },
                        origin: Origin::User,
                    })
                } else {
                    self.corrections
                        .get(&(letter, c.id, n.id))
                        .map(|&role| Tag {
                            role,
                            origin: Origin::User,
                        })
                        .or_else(|| roles.get((track.id, c.id, n.id)))
                };
                if let Some(tag) = tag {
                    tags.insert(n.id, tag);
                } else {
                    missing = true;
                }
            }
        }
        if missing {
            // Keep the full phrase for context, but only fill gaps.
            let inferred = voices::follow(track, range, None, &self.shared)?;
            if !tags.is_empty() {
                fill_unisons(track, &inferred, &mut tags);
            }
            for (id, role) in inferred {
                tags.entry(id).or_insert(Tag {
                    role,
                    origin: Origin::Auto,
                });
            }
        }
        Ok(tags)
    }

    fn merge(
        &self,
        project: &mut Project,
        track: u64,
        sources: &BTreeMap<char, Project>,
        range: [u64; 2],
        roles: &BTreeMap<char, Roles>,
        output: &mut Roles,
    ) -> Result<(), String> {
        // Remove only selected parts. Independent sources may reuse the same note
        // IDs, including when an edit pitches an existing note across the split.
        let t = project.track_mut(track).ok_or(STALE)?;
        for letter in self.parts.values() {
            let source = sources[letter].track(track).ok_or(STALE)?;
            let controls = |t: &Track| {
                t.clips
                    .iter()
                    .filter(|c| !c.control_events.is_empty())
                    .map(|c| (c.id, c.start_tick, c.control_events.clone()))
                    .collect::<Vec<_>>()
            };
            if controls(source) != controls(t) {
                return Err("Cannot isolate changed MIDI expression safely. Choose the entire track to retain its controllers.".into());
            }
        }
        let original = voices::follow(t, range, self.pitch, &self.shared)?;
        for c in t.clips.iter_mut().filter(|c| intersects(c, range)) {
            c.notes.retain(|n| {
                !original
                    .get(&n.id)
                    .is_some_and(|v| self.parts.contains_key(v))
            });
        }
        for (&voice, letter) in &self.parts {
            let source = sources[letter].track(track).ok_or(STALE)?;
            let assignment = self.resolve(
                source,
                *letter,
                range,
                roles.get(letter).unwrap_or(&Roles::default()),
            )?;
            for c in source.clips.iter().filter(|c| intersects(c, range)) {
                check_clip(c)?;
                let mut notes: Vec<_> = c
                    .notes
                    .iter()
                    .copied()
                    .filter(|n| {
                        assignment.get(&n.id).is_some_and(|t| t.role == voice)
                            && in_range(n, c.start_tick, c.length_ticks, range)
                    })
                    .collect();
                if notes.is_empty() {
                    continue;
                }
                // Reuse the original container when the timeline span matches.
                // Independent new clips can have the same ID but different spans.
                let same_span = |other: &Clip| {
                    !other.muted
                        && other.start_tick == c.start_tick
                        && other.length_ticks == c.length_ticks
                };
                let target = project
                    .clip(track, c.id)
                    .filter(|v| same_span(v))
                    .or_else(|| project.track(track)?.clips.iter().find(|v| same_span(v)))
                    .map(|v| v.id);
                let id = match target {
                    Some(id) => id,
                    None => project
                        .add_clip(track, &c.name, c.start_tick, c.length_ticks)
                        .ok_or("Cannot add a MIDI clip for the combined notes.")?,
                };
                for n in &mut notes {
                    let old = n.id;
                    n.id = project.allocate_id();
                    output.set((track, id, n.id), assignment[&old]);
                }
                let dest = project.clip_mut(track, id).ok_or(STALE)?;
                dest.notes.extend(notes);
                dest.notes.sort_by_key(|n| n.start_tick);
            }
        }
        Ok(())
    }
}

#[derive(serde::Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RoleOverride {
    pub clip_id: u64,
    pub note_id: u64,
    pub role: MidiVoice,
}

#[derive(serde::Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct DirectionPart {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub role_overrides: Vec<RoleOverride>,
    pub track: u64,
    pub preview_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<MidiVoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_pitch: Option<u8>,
}

#[derive(Clone, Copy, Serialize)]
pub struct PartNote {
    pub clip_id: u64,
    pub note_id: u64,
    pub start_tick: u64,
    pub pitch: u8,
    pub velocity: u8,
    pub duration_ticks: u64,
    pub channel: Option<u8>,
    pub role: MidiVoice,
    pub(super) source: Origin,
    pub ambiguous_unison: bool,
}
impl PartNote {
    pub fn source(&self) -> &'static str {
        match self.source {
            Origin::Writer => "writer",
            Origin::User => "user",
            Origin::Auto => "auto",
        }
    }
}

impl SessionMemory {
    /// Only the role map changes. Keep the verified mix and retire the old
    /// approval token and any combinations built with its former assignments.
    pub fn correct_parts(
        &mut self,
        active: &mut BatchPreview,
        id: &str,
        track: u64,
        range: [u64; 2],
        edits: &[RoleOverride],
    ) -> Result<String, String> {
        if !(1..=128).contains(&edits.len()) {
            return Err("Choose 1 to 128 notes.".into());
        }
        let p = if active.id == id {
            &mut *active
        } else {
            self.others.iter_mut().find(|p| p.id == id).ok_or(STALE)?
        };
        let notes = p.part_notes(track, range)?;
        let mut updates = BTreeMap::new();
        for e in edits {
            if updates.insert((e.clip_id, e.note_id), e.role).is_some() {
                return Err("Choose one role per note.".into());
            }
        }
        let mut changed = false;
        let mut roles = p.roles.clone();
        for n in notes {
            let tag = if let Some(role) = updates.remove(&(n.clip_id, n.note_id)) {
                changed |= role != n.role || !matches!(n.source, Origin::User);
                Tag {
                    role,
                    origin: Origin::User,
                }
            } else {
                // Keep the other members of a stack in their reviewed roles.
                Tag {
                    role: n.role,
                    origin: n.source,
                }
            };
            roles.set((track, n.clip_id, n.note_id), tag);
        }
        if !updates.is_empty() {
            return Err("Note outside the reviewed track or bars.".into());
        }
        if !changed {
            return Err("The selected notes already have that manual role.".into());
        }
        let next = crate::generate_session_token().map_err(|e| e.to_string())?;
        let label = p.label.clone();
        p.roles = roles;
        p.result["remembered_notes"] = json!(p.roles.len());
        p.id = next.clone();
        self.record(id.to_owned(), label, "replaced");
        for other in self.others.iter_mut().chain(std::iter::once(active)) {
            let Some(parts) = other
                .result
                .get_mut("combined_from")
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for part in parts.iter_mut().filter(|p| p["preview_id"] == id) {
                if part["track"] == track
                    && part["voice"].is_string()
                    && part["split_pitch"].is_null()
                {
                    other.outdated_parts = true;
                } else {
                    // Keep the dependency live if a later edit targets this track.
                    part["preview_id"] = json!(next);
                }
            }
        }
        Ok(next)
    }
}

impl BatchPreview {
    pub fn outdated_parts(&self) -> bool {
        self.outdated_parts
    }
    pub fn part_notes(&self, track: u64, range: [u64; 2]) -> Result<Vec<PartNote>, String> {
        let t = self.after.track(track).ok_or(STALE)?;
        let assigned = Split::default().resolve(t, self.direction, range, &self.roles)?;
        let mut notes: Vec<_> = t
            .clips
            .iter()
            .flat_map(|c| {
                c.notes
                    .iter()
                    .filter(|n| assigned.contains_key(&n.id))
                    .map(move |n| (c.start_tick + n.start_tick, c.id, n))
            })
            .collect();
        notes.sort_unstable_by_key(|&(at, _, n)| {
            (at, n.pitch, n.velocity, n.duration_ticks, n.channel, n.id)
        });
        let mut rows = Vec::with_capacity(notes.len());
        for (i, &(at, clip, n)) in notes.iter().enumerate() {
            let same = |&(other, _, m): &(u64, u64, &MidiNote)| {
                at == other
                    && n.pitch == m.pitch
                    && n.velocity == m.velocity
                    && n.duration_ticks == m.duration_ticks
                    && n.channel == m.channel
            };
            let tag = assigned[&n.id];
            let ambiguous = matches!(tag.origin, Origin::Auto)
                && ((i > 0 && same(&notes[i - 1])) || notes.get(i + 1).is_some_and(same));
            rows.push(PartNote {
                clip_id: clip,
                note_id: n.id,
                start_tick: at,
                pitch: n.pitch,
                velocity: n.velocity,
                duration_ticks: n.duration_ticks,
                channel: n.channel,
                role: tag.role,
                source: tag.origin,
                ambiguous_unison: ambiguous,
            });
        }
        Ok(rows)
    }

    pub(super) fn role_page(
        &self,
        track: u64,
        range: [u64; 2],
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let notes = self.part_notes(track, range)?;
        let rows: Vec<_> = notes.iter().skip(offset).take(limit).collect();
        Ok(json!({"track":track,"range":range,"total":notes.len(),"notes":rows}))
    }

    pub fn remembered_counts(&self, track: u64, range: [u64; 2], voice: MidiVoice) -> [usize; 2] {
        let mut counts = [0; 2];
        if let Some(t) = self.after.track(track) {
            for c in t.clips.iter().filter(|c| intersects(c, range)) {
                for n in &c.notes {
                    if let Some(tag) = self.roles.get((track, c.id, n.id))
                        && tag.role == voice
                        && in_range(n, c.start_tick, c.length_ticks, range)
                    {
                        counts[match tag.origin {
                            Origin::Writer => 0,
                            Origin::User => 1,
                            Origin::Auto => continue,
                        }] += 1;
                    }
                }
            }
        }
        counts
    }

    pub fn voice_counts(
        &self,
        track: u64,
        range: [u64; 2],
        split: Option<u8>,
    ) -> Option<[usize; 3]> {
        let t = self.after.track(track)?;
        if self.before.track(track)?.clips == t.clips {
            return None;
        }
        let mut counts = [0; 3];
        let picker = Split {
            pitch: split,
            ..Default::default()
        };
        for tag in picker
            .resolve(t, self.direction, range, &self.roles)
            .ok()?
            .values()
        {
            counts[tag.role as usize] += 1;
        }
        Some(counts)
    }

    pub fn part_tracks(&self) -> Vec<u64> {
        self.changes
            .iter()
            .filter_map(|change| change.track_id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter(|&id| self.supplies(id))
            .collect()
    }
    pub fn supplies(&self, track: u64) -> bool {
        let (Some(before), Some(after)) = (self.before.track(track), self.after.track(track))
        else {
            return false;
        };
        !before.is_frozen()
            && (before.clips != after.clips || before.audio_clips != after.audio_clips)
    }
}

pub fn stage_combination(
    host: &mut impl LiveHostBackend,
    parts: &[DirectionPart],
    range: [u64; 2],
) -> Result<Value, String> {
    if !host.supports_direction_intent() {
        return Err("Combining directions requires a desktop comparison.".into());
    }
    if !(2..=64).contains(&parts.len()) {
        return Err("Select between 2 and 64 parts.".into());
    }
    host.prepare_preview()?;
    if host.memory().others.len() >= 3 {
        return Err("All four directions are in use. Discard one before combining.".into());
    }
    let current = host.project().clone();
    let revision = host.edit_revision();
    let mut picked = BTreeMap::new();
    let mut splits = BTreeMap::<u64, Split>::new();
    let mut sources = BTreeMap::new();
    let mut roles = BTreeMap::new();
    let mut intent = Vec::new();
    let mut labels = Vec::new();
    let mut provenance = Vec::new();
    let mut policy = Policy::new();
    let mut preserve = Preserve::default();
    for part in parts {
        let track = part.track;
        host.check_preview_apply(&part.preview_id)?;
        let p = find(host, &part.preview_id).ok_or(STALE)?;
        policy.extend(p.policy.iter().cloned());
        preserve.merge(&p.preserve);
        if !p.grouped() || !p.is_current(revision, &current) {
            return Err(STALE.into());
        }
        if !p.supplies(track) {
            return Err(format!(
                "Direction {} has no clip changes on track {track}.",
                p.direction
            ));
        }
        sources
            .entry(p.direction)
            .or_insert_with(|| p.after.clone());
        roles.entry(p.direction).or_insert_with(|| p.roles.clone());
        if !part.role_overrides.is_empty() && (part.voice.is_none() || part.split_pitch.is_some()) {
            return Err("Role corrections require Auto on a MIDI part.".into());
        }
        let name = &current.track(track).ok_or(STALE)?.name;
        let mut info = json!({"track":track,"direction":p.direction,"preview_id":p.id});
        if let Some(voice) = part.voice {
            if picked.contains_key(&track) {
                return Err("Choose a whole track or its MIDI voices, not both.".into());
            }
            let split = splits.entry(track).or_default();
            for correction in &part.role_overrides {
                let key = (p.direction, correction.clip_id, correction.note_id);
                let valid = p.after.clip(track, key.1).is_some_and(|c| {
                    intersects(c, range)
                        && c.notes.iter().any(|n| {
                            n.id == key.2 && in_range(n, c.start_tick, c.length_ticks, range)
                        })
                });
                if !valid || split.corrections.insert(key, correction.role).is_some() {
                    return Err(
                        "Each corrected note must appear once in this source and range.".into(),
                    );
                }
            }
            let pitch = part.split_pitch;
            if voice == MidiVoice::Chords && pitch.is_some() {
                return Err(
                    "Chords require Auto. Omit split_pitch for all parts on this track.".into(),
                );
            }
            if pitch.is_some_and(|p| !(1..=127).contains(&p))
                || (!split.parts.is_empty() && split.pitch != pitch)
            {
                return Err(
                    "Use auto for all voices or specify the same split_pitch (1–127).".into(),
                );
            }
            split.pitch = pitch;
            if split.parts.insert(voice, p.direction).is_some() {
                return Err(format!(
                    "Choose only one {voice:?} source on track {track}."
                ));
            }
            if p.projects().0.track(track).ok_or(STALE)?.clips
                == p.projects().1.track(track).ok_or(STALE)?.clips
            {
                return Err("Choose a source with MIDI edits.".into());
            }
            info["mode"] = json!(if pitch.is_some() {
                "pitch"
            } else {
                "automatic"
            });
            info["voice"] = json!(voice);
            info["split_pitch"] = json!(pitch);

            // A density or velocity target over both parts is not a constraint
            // on either register alone. Exact combinations cannot be rewritten.
        } else {
            if part.split_pitch.is_some() {
                return Err("Specify melody or bass when setting split_pitch.".into());
            }
            if splits.contains_key(&track) || picked.insert(track, p.direction).is_some() {
                return Err(format!(
                    "Choose one whole source or separate MIDI voices for track {track}."
                ));
            }
            labels.push(format!("{name} from {}", p.direction));
            intent.extend(p.intent.iter().filter(|g| g.track == track).copied());
        }
        provenance.push(info);
    }
    if sources.len() < 2 {
        return Err("Select parts from at least two directions.".into());
    }
    for (&track, split) in &mut splits {
        let base = current.track(track).ok_or(STALE)?;
        split.find_shared(base, &sources, range)?;
        if split
            .corrections
            .keys()
            .any(|key| split.shared.contains(&key.2))
        {
            return Err("Common backing stays original. Choose a changed note.".into());
        }
        for (&voice, &letter) in &split.parts {
            let t = sources[&letter].track(track).ok_or(STALE)?;
            let assigned = split.resolve(t, letter, range, &roles[&letter])?;
            let count = assigned.values().filter(|tag| tag.role == voice).count();
            if count == 0 {
                return Err(format!(
                    "No distinct {voice:?} notes from {letter} on track {track}. Choose another source or keep the original part."
                ));
            }
            let info = provenance
                .iter_mut()
                .find(|x| x["track"] == track && x["voice"] == json!(voice))
                .ok_or(STALE)?;
            let mut writer = 0;
            let mut user = 0;
            for tag in assigned.values().filter(|tag| tag.role == voice) {
                match tag.origin {
                    Origin::Writer => writer += 1,
                    Origin::User => user += 1,
                    Origin::Auto => {}
                }
            }
            let inferred = count - writer - user;
            info["role_sources"] = json!({"writer":writer,"user":user,"auto":inferred});
            info["note_count"] = json!(count);
            info["shared_notes"] = json!(split.shared.len());
            let role = match voice {
                MidiVoice::Melody => "melody",
                MidiVoice::Bass => "bass",
                MidiVoice::Chords => "chords",
            };
            let mode = match split.pitch {
                Some(pitch) => format!(
                    "{} {}",
                    if voice == MidiVoice::Melody {
                        "≥"
                    } else {
                        "<"
                    },
                    format_pitch(pitch)
                ),
                None if writer + user > 0 => {
                    format!("{writer} written, {user} manual, {inferred} auto")
                }
                None => "auto".into(),
            };
            labels.push(format!(
                "{role} from {letter} on {} ({mode}, {count} notes)",
                base.name
            ));
        }
        if !split.shared.is_empty() {
            labels.push(format!("{} shared notes kept once", split.shared.len()));
        }
    }
    for (&track, letter) in &picked {
        let t = current.track(track).ok_or(STALE)?;
        if t.edit_group != 0
            && sources[letter].track(track).ok_or(STALE)?.audio_clips != t.audio_clips
            && current
                .tracks
                .iter()
                .any(|m| m.edit_group == t.edit_group && picked.get(&m.id) != Some(letter))
        {
            return Err("Choose the same source for all linked audio tracks.".into());
        }
    }
    let brief = Brief {
        preserve,
        policy,
        description: labels.join(", "),
        intent,
    };
    let result = stage(
        host,
        &[],
        EditSync::SEQUENCE | EditSync::AUDIO,
        format!("{EDIT_LABEL_PREFIX}Combined"),
        true,
        brief,
        move |project, _, output| {
            // Alternatives allocate from the same counter. Keep existing IDs for
            // spanning clips and verse events, but namespace new events per clip.
            project.ensure_valid_next_id();
            let first_new = project.next_id;
            for (track, letter) in picked {
                let source = sources[&letter].track(track).ok_or(STALE)?;
                let mut clips = source.clips.clone();
                for c in &mut clips {
                    let old_clip = c.id;
                    let fresh = project.clip(track, old_clip).is_none();
                    if fresh {
                        c.id = project.allocate_id();
                    }
                    let dest = c.id;
                    c.remap_event_ids(|id| {
                        let next = if fresh || id >= first_new {
                            project.allocate_id()
                        } else {
                            id
                        };
                        if let Some(tag) = roles[&letter].get((track, old_clip, id)) {
                            output.set((track, dest, next), tag);
                        }
                        next
                    });
                }
                let mut audio = source.audio_clips.clone();
                for c in &mut audio {
                    if project.audio_clip(track, c.id).is_none() {
                        c.id = project.allocate_id();
                    }
                }
                let t = project.track_mut(track).ok_or(STALE)?;
                t.clips = clips;
                t.audio_clips = audio;
            }
            for (track, split) in splits {
                split.merge(project, track, &sources, range, &roles, output)?;
            }
            Ok(json!({"ok":true,"combined_from":provenance,"range":range}))
        },
    )?;
    host.batch_preview().as_mut().ok_or(STALE)?.combined_range = Some(range);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_labels_reserve_roles_at_identical_unisons() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        let c = p.add_clip(t, "Phrase", 0, 3840).unwrap();
        let ids = [0; 3].map(|_| p.add_note(t, c, 60, 80, 0, 480).unwrap());
        let mut roles = Roles::default();
        roles.written(t, c, ids[0], MidiVoice::Melody);
        roles.written(t, c, ids[1], MidiVoice::Bass);
        let tags = Split::default()
            .resolve(p.track(t).unwrap(), 'A', [0, 3840], &roles)
            .unwrap();
        assert_eq!(tags[&ids[2]].role, MidiVoice::Chords);
        assert!(matches!(tags[&ids[2]].origin, Origin::Auto));
        assert_eq!(tags[&ids[0]].role, MidiVoice::Melody);
        assert_eq!(tags[&ids[1]].role, MidiVoice::Bass);
    }

    #[test]
    fn combines_three_overlapping_parts_or_keeps_original_chords() {
        let mut base = Project::default();
        let t = base.add_track("Piano").unwrap();
        let c = base.add_clip(t, "Song", 0, 3840).unwrap();
        let version = |offset: u8| {
            let mut p = base.clone();
            for pitch in [40, 55, 60, 64, 76] {
                p.add_note(t, c, pitch + offset, 80, 0, 960).unwrap();
            }
            p
        };
        let sources = BTreeMap::from([('A', version(1)), ('B', version(2)), ('C', version(3))]);
        let mut split = Split {
            parts: BTreeMap::from([(MidiVoice::Melody, 'A'), (MidiVoice::Bass, 'B')]),
            ..Default::default()
        };
        for harmony in [[55, 60, 64], [58, 63, 67]] {
            let mut p = version(0);
            split
                .find_shared(p.track(t).unwrap(), &sources, [0, 3840])
                .unwrap();
            split
                .merge(
                    &mut p,
                    t,
                    &sources,
                    [0, 3840],
                    &Default::default(),
                    &mut Default::default(),
                )
                .unwrap();
            let mut pitches: Vec<_> = p
                .clip(t, c)
                .unwrap()
                .notes
                .iter()
                .map(|n| n.pitch)
                .collect();
            pitches.sort_unstable();
            assert_eq!(pitches, [42, harmony[0], harmony[1], harmony[2], 77]);
            split.parts.insert(MidiVoice::Chords, 'C');
        }
    }

    #[test]
    fn automatic_split_keeps_shared_backing_and_ignores_colliding_source_ids() {
        let mut p = Project::default();
        let t = p.add_track("Piano").unwrap();
        let c = p.add_clip(t, "Song", 0, 7680).unwrap();
        let held = p.add_note(t, c, 55, 62, 0, 7200).unwrap();
        let mut a = p.clone();
        let mut b = p.clone();
        for i in 0..8 {
            for (song, upper, lower) in [
                (&mut a, 72 - 2 * i, 48 + 3 * i),
                (&mut b, 76 - 2 * i, 50 + 3 * i),
            ] {
                song.add_note(t, c, upper, 86, u64::from(i) * 960, 480)
                    .unwrap();
                song.add_note(t, c, lower, 72, u64::from(i) * 960, 760)
                    .unwrap();
            }
        }
        let sources = BTreeMap::from([('A', a), ('B', b)]);
        let mut split = Split {
            parts: BTreeMap::from([(MidiVoice::Melody, 'A'), (MidiVoice::Bass, 'B')]),
            ..Default::default()
        };
        split
            .find_shared(p.track(t).unwrap(), &sources, [0, 7680])
            .unwrap();
        assert_eq!(split.shared.iter().copied().collect::<Vec<_>>(), [held]);
        split
            .merge(
                &mut p,
                t,
                &sources,
                [0, 7680],
                &Default::default(),
                &mut Default::default(),
            )
            .unwrap();
        let notes = &p.clip(t, c).unwrap().notes;
        assert_eq!(notes.len(), 17);
        assert_eq!(notes.iter().filter(|n| n.id == held).count(), 1);
        for n in notes.iter().filter(|n| n.id != held) {
            let i = (n.start_tick / 960) as u8;
            assert_eq!(
                n.pitch,
                if n.velocity == 86 {
                    72 - 2 * i
                } else {
                    50 + 3 * i
                }
            );
        }
    }

    #[test]
    fn split_keeps_held_notes_unchosen_register_and_original_expression() {
        let mut p = Project::default();
        let track = p.add_track("Piano").unwrap();
        let id = p.add_clip(track, "Song", 0, 11520).unwrap();
        for (at, pitch) in [(3600, 62), (3840, 52), (4320, 72), (7440, 67), (8640, 71)] {
            p.add_note(track, id, pitch, 90, at, 480).unwrap();
        }
        let point = p.allocate_id();
        p.clip_mut(track, id)
            .unwrap()
            .control_events
            .push(daw_core::MidiControlPoint {
                id: point,
                tick: 3900,
                kind: daw_core::MidiControlKind::ControlChange(1),
                value: 40,
                channel: None,
            });
        let before = p.clip(track, id).unwrap().clone();
        let mut a = p.clone();
        let proposed = a.clip_mut(track, id).unwrap();
        proposed.notes[1].pitch = 41;
        proposed.notes[2].pitch = 60;
        proposed.notes[2].channel = Some(3);
        proposed.control_events[0].value = 75;
        let split = Split {
            corrections: Default::default(),
            shared: Default::default(),
            pitch: Some(60),
            parts: BTreeMap::from([(MidiVoice::Melody, 'A')]),
        };
        assert!(
            split
                .merge(
                    &mut p,
                    track,
                    &BTreeMap::from([('A', a.clone())]),
                    [3840, 7680],
                    &Default::default(),
                    &mut Default::default()
                )
                .is_err()
        );
        a.clip_mut(track, id)
            .unwrap()
            .control_events
            .clone_from(&before.control_events);
        split
            .merge(
                &mut p,
                track,
                &BTreeMap::from([('A', a)]),
                [3840, 7680],
                &Default::default(),
                &mut Default::default(),
            )
            .unwrap();
        let result = p.clip(track, id).unwrap();
        assert_eq!(result.notes.len(), 5);
        for i in [0, 1, 3, 4] {
            assert_eq!(result.notes[i], before.notes[i]);
        }
        assert_eq!(result.notes[2].pitch, 60);
        assert_eq!(result.notes[2].channel, Some(3));
        assert_eq!(result.control_events, before.control_events);
    }
}
