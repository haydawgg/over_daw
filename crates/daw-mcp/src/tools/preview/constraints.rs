//! Explicit protections travel with the staged snapshot. Journal prose is never a lock.
use super::*;

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preserve {
    track_ids: Vec<u64>,
    ranges: Vec<[u64; 2]>,
}

impl Preserve {
    pub(in crate::tools) fn empty(&self) -> bool {
        self.ranges.is_empty() && self.track_ids.is_empty()
    }
    pub(super) fn merge(&mut self, other: &Self) {
        for id in &other.track_ids {
            if !self.track_ids.contains(id) {
                self.track_ids.push(*id);
            }
        }
        for range in &other.ranges {
            if !self.ranges.contains(range) {
                self.ranges.push(*range);
            }
        }
    }
    fn intersects(&self, start: u64, len: u64) -> bool {
        self.ranges
            .iter()
            .any(|&[a, b]| start < b && start.saturating_add(len) > a)
    }

    // Preserve all routing, mixer, conductor and device settings. For ordinary
    // spanning clips retain every gate touching a protected interval. Complex
    // sources stay indivisible so repeats, trims and takes cannot hide changes.
    fn projection(&self, mut p: Project) -> Project {
        p.next_id = 0;
        // A revision starts from a proposal staged earlier. Playing or seeking
        // the song in between is listening, not an edit.
        p.transport.playing = false;
        p.transport.playhead_tick = 0;
        p.phrase_links = Default::default();
        for t in &mut p.tracks {
            if self.track_ids.contains(&t.id) {
                continue;
            }
            t.audio_clips
                .retain(|c| self.intersects(c.start_tick, c.length_ticks));
            t.clips.retain_mut(|c| {
                if !self.intersects(c.start_tick, c.length_ticks) {
                    return false;
                }
                if !c.looped && c.offset_ticks == 0 && c.takes.is_empty() && c.pattern.is_none() {
                    c.notes.retain(|n| {
                        self.intersects(c.start_tick.saturating_add(n.start_tick), n.duration_ticks)
                    });
                    c.notes.sort_by_key(|n| n.id);
                    // Preserve the points within every guard, including their
                    // order. A later point cannot change an earlier performance,
                    // and what earlier points leave on is compared on arrival.
                    if c.trimmed_notes.is_empty()
                        && c.trimmed_takes.is_empty()
                        && c.trimmed_control_events.is_empty()
                        && c.trim_chase_ids.is_empty()
                    {
                        c.control_events.retain(|point| {
                            self.intersects(c.start_tick.saturating_add(point.tick), 1)
                        });
                    }
                }
                true
            });
        }
        p
    }

    /// Whether `after` leaves everything protected in `before` as it was.
    #[must_use]
    pub fn allows(&self, before: &Project, after: &Project) -> bool {
        self.check(before, after).is_ok()
    }

    pub(in crate::tools) fn check(&self, before: &Project, after: &Project) -> Result<(), String> {
        if self.empty() {
            return Ok(());
        }
        if self.ranges.iter().any(|[a, b]| a >= b)
            || self.track_ids.iter().any(|&id| before.track(id).is_none())
        {
            return Err(crate::protocol::recovery(
                "invalid_argument",
                "Use existing track IDs and increasing tick pairs.",
                Some("preserve"),
            ));
        }
        if self.projection(before.clone()) != self.projection(after.clone()) {
            return Err(crate::protocol::recovery(
                "preservation_conflict",
                "This proposal affects protected material, routing or global settings. Inspect linked copies and spanning clips. Choose a narrower change.",
                Some("preserve"),
            ));
        }
        if let Some(reason) = arrival::conflict(before, after, &self.ranges) {
            return Err(crate::protocol::recovery(
                "preservation_conflict",
                reason,
                Some("preserve"),
            ));
        }
        Ok(())
    }
}

/// Make a separate velocity-only child, keeping the parent available for A/B.
pub(in crate::tools) fn dynamics(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let id = required_id(args)?;
    let track = args["track"].as_u64().ok_or("Use a numeric track ID")?;
    let a = args["start_tick"].as_u64().ok_or("Missing start_tick")?;
    let b = args["end_tick"].as_u64().ok_or("Missing end_tick")?;
    let delta = args["velocity_delta"]
        .as_i64()
        .ok_or("Missing velocity_delta")?;
    if a >= b || delta == 0 || !(-24..=24).contains(&delta) {
        return Err(crate::protocol::recovery(
            "invalid_argument",
            "Choose increasing ticks and a nonzero velocity_delta between -24 and 24.",
            Some(if a >= b { "end_tick" } else { "velocity_delta" }),
        ));
    }
    host.prepare_preview()?;
    let revision = host.edit_revision();
    let live = host.project().clone();
    let p = find(host, id).ok_or_else(stale)?;
    if !p.is_current(revision, &live) || p.outdated_parts {
        return Err(stale());
    }
    if p.locked_parent.is_some() || p.combined_range.is_some() {
        return Err("Use audition_preview refine for protected combinations.".into());
    }
    verify_media_receipt(&p.media_receipt)?;
    let mut project = p.after.clone();
    let roles = p.roles.clone();
    let sync = p.sync | EditSync::SEQUENCE;
    let brief = Brief {
        policy: p.policy.clone(),
        intent: p.intent.clone(),
        preserve: p.preserve.clone(),
        description: format!(
            "{} with velocity {delta:+} on track {track} at ticks {a}–{b}. Compare attacks at matched level.",
            p.direction
        ),
    };
    let t = project.track_mut(track).ok_or_else(|| {
        crate::protocol::recovery("missing_target", "Unknown dynamics track", Some("track"))
    })?;
    if t.muted || t.is_frozen() {
        return Err("Choose an active MIDI track.".into());
    }
    let mut changed = 0;
    for c in &mut t.clips {
        if c.muted || c.start_tick >= b || c.start_tick.saturating_add(c.length_ticks) <= a {
            continue;
        }
        if c.looped
            || c.offset_ticks != 0
            || c.pattern.is_some()
            || !c.takes.is_empty()
            || !p.after.linked_copies(c.id).is_empty()
        {
            return Err("Use a plain independent MIDI clip for a dynamics revision.".into());
        }
        for n in &mut c.notes {
            let start = c.start_tick.saturating_add(n.start_tick);
            if start < a
                || start >= b
                || start.saturating_add(n.duration_ticks) > b
                || n.start_tick.saturating_add(n.duration_ticks) > c.length_ticks
            {
                continue;
            }
            let velocity = (i64::from(n.velocity) + delta).clamp(1, 127) as u8;
            changed += usize::from(velocity != n.velocity);
            n.velocity = velocity;
        }
    }
    if changed == 0 {
        return Err("No complete notes changed. Keep the current choice.".into());
    }
    if !daw_core::edit::undoable_change(&live, &project) {
        return Err("This is Original. Keep Original instead.".into());
    }
    let label = format!("{EDIT_LABEL_PREFIX}Revise {} dynamics", p.direction);
    stage(
        host,
        &[],
        sync,
        label,
        true,
        brief,
        move |candidate, _, tags| {
            *candidate = project;
            *tags = roles;
            Ok(
                json!({"parent_preview_id":id,"revision_delta":{"track_id":track,"velocity_delta":delta,"changed_notes":changed,"range_ticks":[a,b]}}),
            )
        },
    )
}
