//! Build a private candidate from a reviewed combination. Only fully contained
//! events of the chosen role may change. No batch replay or mixer edits.
use super::*;
use daw_core::MidiNote;
use std::collections::BTreeSet;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    clip_id: u64,
    start_tick: u64,
    duration_ticks: u64,
    pitch: u8,
    velocity: u8,
    channel: Option<u8>,
}

pub struct Refinement {
    parent: String,
    range: [u64; 2],
    id: String,
    project: Project,
    roles: Roles,
    description: String,
    report: Value,
}
impl Refinement {
    pub fn project(&self) -> &Project {
        &self.project
    }
    pub fn report(&self) -> &Value {
        &self.report
    }
}

type Keys = BTreeSet<(u64, u64)>;

// Compare a multiset including duplicates and identities. Preserve all
// controllers, clip settings, other tracks and global settings as well.
fn protected(mut p: Project, track: u64, editable: &Keys) -> Project {
    p.next_id = 0;
    if let Some(t) = p.track_mut(track) {
        for c in &mut t.clips {
            c.notes.retain(|n| !editable.contains(&(c.id, n.id)));
            c.notes.sort_by_key(|n| n.id);
        }
    }
    p
}

fn phrase(p: &Project, track: u64, keys: &Keys) -> Vec<PhraseNote> {
    let mut notes = Vec::new();
    for c in &p.track(track).unwrap().clips {
        for n in c.notes.iter().filter(|n| keys.contains(&(c.id, n.id))) {
            notes.push(PhraseNote {
                at: c.start_tick + n.start_tick,
                length: n.duration_ticks,
                pitch: n.pitch,
                velocity: n.velocity,
                channel: n.channel,
            });
        }
    }
    notes.sort_unstable();
    notes
}

impl BatchPreview {
    pub fn refine(
        &self,
        track: u64,
        voice: MidiVoice,
        range: [u64; 2],
        method: &str,
        notes: Option<&Value>,
    ) -> Result<Refinement, String> {
        let full = self
            .combined_range
            .ok_or("Choose a verified combination first.")?;
        if self.outdated_parts
            || !self.supplies(track)
            || range[0] < full[0]
            || range[1] > full[1]
            || range[0] >= range[1]
        {
            return Err("Choose a current MIDI track and bars within the combination.".into());
        }
        if !matches!(
            method,
            "replace" | "sparser" | "softer" | "stronger" | "syncopate"
        ) {
            return Err("Unknown refinement method.".into());
        }
        let parts = self.part_notes(track, full)?;
        let mut roles = self.roles.clone();
        let mut editable = Keys::new();
        let mut onsets = BTreeSet::new();
        for n in &parts {
            // Freeze the full phrase's assignments before narrowing the edit.
            roles.set(
                (track, n.clip_id, n.note_id),
                roles::Tag {
                    role: n.role,
                    origin: n.source,
                },
            );
            if n.role == voice
                && n.start_tick >= range[0]
                && n.start_tick.saturating_add(n.duration_ticks) <= range[1]
            {
                editable.insert((n.clip_id, n.note_id));
                onsets.insert(n.start_tick);
            }
        }
        if editable.is_empty() {
            return Err(format!("No complete {voice:?} notes in these bars."));
        }
        let mut project = self.after.clone();
        let mut revised = Keys::new();
        if method == "replace" {
            let notes: Vec<Replacement> =
                serde_json::from_value(notes.cloned().ok_or("Supply replacement notes.")?)
                    .map_err(|e| format!("Invalid replacement notes: {e}"))?;
            if !(1..=1024).contains(&notes.len()) {
                return Err("Supply 1 to 1024 notes.".into());
            }
            for c in &mut project.track_mut(track).ok_or(STALE)?.clips {
                c.notes.retain(|n| !editable.contains(&(c.id, n.id)));
            }
            let clips: BTreeSet<_> = editable.iter().map(|k| k.0).collect();
            for n in notes {
                let c = project
                    .clip(track, n.clip_id)
                    .ok_or("Unknown target clip.")?;
                let end = n
                    .start_tick
                    .checked_add(n.duration_ticks)
                    .ok_or("Invalid note end.")?;
                if !clips.contains(&n.clip_id)
                    || n.start_tick < range[0].max(c.start_tick)
                    || end > range[1].min(c.start_tick.saturating_add(c.length_ticks))
                    || n.duration_ticks == 0
                    || n.pitch > 127
                    || !(1..=127).contains(&n.velocity)
                    || n.channel.is_some_and(|ch| ch > 15)
                {
                    return Err(
                        "Replacement must be valid MIDI inside the chosen bars and source clip."
                            .into(),
                    );
                }
                let start_tick = n.start_tick - c.start_tick;
                let id = project.allocate_id();
                project
                    .clip_mut(track, n.clip_id)
                    .ok_or(STALE)?
                    .notes
                    .push(MidiNote {
                        id,
                        start_tick,
                        duration_ticks: n.duration_ticks,
                        pitch: n.pitch,
                        velocity: n.velocity,
                        channel: n.channel,
                    });
                roles.written(track, n.clip_id, id, voice);
                revised.insert((n.clip_id, id));
            }
            for id in clips {
                project
                    .clip_mut(track, id)
                    .ok_or(STALE)?
                    .notes
                    .sort_by_key(|n| n.start_tick);
            }
        } else {
            if notes.is_some() {
                return Err("Use replace for custom notes.".into());
            }
            let alternate: BTreeSet<_> = onsets.into_iter().skip(1).step_by(2).collect();
            for c in &mut project.track_mut(track).ok_or(STALE)?.clips {
                c.notes.retain_mut(|n| {
                    let key = (c.id, n.id);
                    if !editable.contains(&key) {
                        return true;
                    }
                    let at = c.start_tick + n.start_tick;
                    match method {
                        "sparser" if alternate.contains(&at) => return false,
                        "softer" => n.velocity = n.velocity.saturating_sub(12).max(1),
                        "stronger" => n.velocity = n.velocity.saturating_add(12).min(127),
                        "syncopate" if alternate.contains(&at) => {
                            let delay = u64::from(daw_core::PPQ) / 4;
                            if at.saturating_add(n.duration_ticks).saturating_add(delay)
                                <= range[1].min(c.start_tick.saturating_add(c.length_ticks))
                            {
                                n.start_tick += delay;
                            }
                        }
                        _ => {}
                    }
                    revised.insert(key);
                    true
                });
                if method == "syncopate" && c.notes.iter().any(|n| revised.contains(&(c.id, n.id)))
                {
                    c.notes.sort_by_key(|n| n.start_tick);
                }
            }
        }
        project.normalize_derived_state();
        project.edit_budget_error(&self.before)?;
        roles.prune(&project);
        if protected(self.after.clone(), track, &editable)
            != protected(project.clone(), track, &revised)
        {
            return Err("Refinement changed locked material.".into());
        }
        let old = phrase(&self.after, track, &editable);
        let new = phrase(&project, track, &revised);
        if old == new {
            return Err("No musical change. Try another variation or a wider selection.".into());
        }
        let locked = parts.len() - editable.len();
        let description = format!(
            "{voice:?} on {} · {method} · {} → {} notes. {locked} other notes locked on this track.",
            self.after.track(track).ok_or(STALE)?.name,
            editable.len(),
            revised.len()
        );
        let feedback = phrase_feedback(&project, track, Some(voice), range, &old, &new);
        let report = json!({"feedback":feedback,"parent_id":self.id,"track":track,"voice":voice,"method":method,"range":range,
            "previous_notes":editable.len(),"new_notes":revised.len(),"locked_notes":locked});
        Ok(Refinement {
            parent: self.id.clone(),
            range,
            id: crate::generate_session_token().map_err(|e| e.to_string())?,
            project,
            roles,
            description,
            report,
        })
    }
}

impl SessionMemory {
    pub fn install_refinement(
        &mut self,
        active: &mut BatchPreview,
        r: Refinement,
    ) -> Result<String, String> {
        let p = if active.id == r.parent {
            active
        } else {
            self.others
                .iter_mut()
                .find(|p| p.id == r.parent)
                .ok_or(STALE)?
        };
        if p.outdated_parts {
            return Err(STALE.into());
        }
        p.preserve.check(&p.before, &r.project)?;
        p.result["parent_preview_id"] = json!(r.parent);
        let label = p.label.clone();
        // The parent batch no longer describes this performance. Only the
        // fresh preview ID identifies the exact revision heard by the user.
        p.actions.clear();
        p.id = r.id.clone();
        p.roles = r.roles;
        // A later Compare all may render the exact same project against
        // different plug-in or media state. Keep the narrower guard alive.
        p.locked_parent = Some((std::mem::replace(&mut p.after, r.project), r.range));
        p.description = r.description;
        p.original_proposal = None;
        p.changes = summary::changes(&p.before, &p.after);
        p.listen_tick = p.changes.iter().filter_map(|c| c.listen_tick).min();
        p.result["changes"] = json!(p.changes.iter().take(MAX_BATCH_ACTIONS).collect::<Vec<_>>());
        p.result["change_count"] = json!(p.changes.len());
        p.result["listen_tick"] = json!(p.listen_tick);
        p.result["remembered_notes"] = json!(p.roles.len());
        p.result["description"] = json!(p.description);
        p.result["refinement"] = r.report;
        p.result["beat_check"] = json!(super::super::beat_report::preview_check(
            &p.before, &p.after
        ));
        classify(&mut p.result, &p.policy);
        self.record(r.parent, label, "replaced");
        Ok(r.id)
    }
}

impl BatchPreview {
    /// Vary only notes that the staged proposal actually changed. A pre-existing
    /// backing part in the same clip keeps its original gates and accents.
    pub fn performance_trials(
        &self,
        track: u64,
        clip: u64,
        range: [u64; 2],
        goal: &str,
        iterations: u64,
    ) -> Result<Vec<Refinement>, String> {
        let t = self.after.track(track).ok_or(STALE)?;
        let c = self.after.clip(track, clip).ok_or(STALE)?;
        if !self.sync.contains(EditSync::SEQUENCE)
            || self.outdated_parts
            || self.combined_range.is_some()
            || self.locked_parent.is_some()
            || t.is_frozen()
            || t.muted
            || c.muted
            || c.pattern.is_some()
            || c.looped
            || c.offset_ticks != 0
            || !c.takes.is_empty()
            || !c.trimmed_takes.is_empty()
            || !c.trimmed_notes.is_empty()
            || c.notes.len() > 4096
            || range[0] >= range[1]
            || !(1..=3).contains(&iterations)
        {
            return Err("Choose a first-pass direction with a plain MIDI clip of at most 4096 notes and 1–3 trials.".into());
        }
        let old: HashMap<_, _> = self
            .before
            .clip(track, clip)
            .into_iter()
            .flat_map(|c| &c.notes)
            .map(|n| (n.id, n))
            .collect();
        let meter = self.after.signature_map();
        let mut trials = vec![];
        for step in 1..=iterations {
            let mut project = self.after.clone();
            let mut edits = vec![];
            for n in &c.notes {
                let at = c.start_tick.saturating_add(n.start_tick);
                if old.get(&n.id) == Some(&n)
                    || at < range[0]
                    || at.saturating_add(n.duration_ticks)
                        > range[1].min(c.start_tick.saturating_add(c.length_ticks))
                {
                    continue;
                }
                let mut next = *n;
                let amount = (step * 6) as i16;
                let delta = match goal {
                    "space" => {
                        next.duration_ticks =
                            (n.duration_ticks.saturating_mul(100 - step * 18) / 100).max(1);
                        0
                    }
                    "lift" => {
                        let fraction = (at - range[0]) as f64 / (range[1] - range[0]) as f64;
                        (f64::from(amount) * (2. * fraction - 1.)).round() as i16
                    }
                    "punch" => {
                        let beat = meter.beat_index(at);
                        let near = (at - meter.beat_tick(beat)).min(meter.beat_tick(beat + 1) - at);
                        if near <= u64::from(daw_core::PPQ) / 16 {
                            amount
                        } else {
                            -amount
                        }
                    }
                    _ => return Err("Unknown performance goal.".into()),
                };
                next.velocity = (i16::from(n.velocity) + delta).clamp(1, 127) as u8;
                if next != *n {
                    edits.push(next);
                }
            }
            if edits.is_empty() {
                continue;
            }
            project.update_notes(track, clip, &edits);
            project.normalize_derived_state();
            if project
                .clip(track, clip)
                .is_none_or(|new| new.control_events != c.control_events)
            {
                return Err(
                    "This trial would alter expression events. Choose another passage.".into(),
                );
            }
            if !daw_core::edit::undoable_change(&self.before, &project)
                || trials
                    .last()
                    .is_some_and(|r: &Refinement| r.project == project)
            {
                continue;
            }
            project.edit_budget_error(&self.before)?;
            let description = format!(
                "Compare {goal} on {} · trial {step} · {} changed notes, pitches and attacks retained.",
                t.name,
                edits.len()
            );
            trials.push(Refinement {
                parent: self.id.clone(),
                range,
                id: crate::generate_session_token().map_err(|e| e.to_string())?,
                project,
                roles: self.roles.clone(),
                description,
                report: json!({
                    "parent_id":self.id, "track":track, "clip_id":clip, "goal":goal,
                    "step":step, "range":range, "edited_notes":edits.len()
                }),
            });
        }
        if trials.is_empty() {
            return Err("No changed notes eligible for this goal in the compared range.".into());
        }
        Ok(trials)
    }
}
