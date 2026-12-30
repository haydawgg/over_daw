//! How a clip's controllers follow its notes through a time transform.
//!
//! A sustain pedal, bend or expression curve belongs to a passage, not to a
//! single note. When a transform takes every note of the clip the whole
//! performance moves, controllers included. When it takes some of them, only
//! key pressure (which names its note) can follow: a pedal or a bend is
//! shared with the notes that stay.

use super::comp_expression::neutral;
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Which notes a transform moved, and where from.
pub(super) enum Moved {
    Everything,
    Some(Vec<MovedNote>),
}

pub(super) struct MovedNote {
    old: MidiNote,
    index: usize,
}

impl Moved {
    /// Call before moving the notes.
    pub(super) fn of(clip: &Clip, targeted: &[usize]) -> Self {
        if targeted.len() == clip.notes.len() {
            return Self::Everything;
        }
        Self::Some(
            targeted
                .iter()
                .map(|&index| MovedNote {
                    old: clip.notes[index],
                    index,
                })
                .collect(),
        )
    }

    /// Reversing a cropped selection mirrors only the performance the clip
    /// can play. Hidden notes do not claim a live channel curve, and
    /// pressure beyond the gate of a selected note stays in the offcut.
    pub(super) fn for_reverse(clip: &Clip, audible: &[usize], end: u64) -> Self {
        if audible.len() == clip.notes.iter().filter(|n| n.start_tick < end).count() {
            return Self::Everything;
        }
        Self::Some(
            audible
                .iter()
                .map(|&index| {
                    let mut old = clip.notes[index];
                    old.duration_ticks = old.duration_ticks.min(end - old.start_tick);
                    MovedNote { old, index }
                })
                .collect(),
        )
    }
}

/// Bank, program and RPN/NRPN messages set an instrument up. They are
/// commands sent in order, not a curve that can be played backwards.
fn is_setup(kind: MidiControlKind) -> bool {
    matches!(
        kind,
        MidiControlKind::ProgramChange | MidiControlKind::ControlChange(0 | 6 | 32 | 38 | 96..=101)
    )
}

/// The value a controller rests at when nothing has moved it, if known.
fn resting(kind: MidiControlKind) -> Option<i16> {
    match kind {
        // The pedals and switches next to sustain, breath and foot.
        MidiControlKind::ControlChange(2 | 4 | 65..=69) => Some(0),
        _ => neutral(kind),
    }
}

/// Stretches controllers about `anchor` like the notes they accompany.
/// Points before the anchor (a pedal pressed early, a patch) stay.
pub(super) fn scale(
    clip: &mut Clip,
    moved: &Moved,
    anchor: u64,
    track_channel: u8,
    scaled: impl Fn(u64) -> u64,
) {
    match moved {
        Moved::Everything => {
            for point in &mut clip.control_events {
                if point.tick > anchor {
                    point.tick = anchor.saturating_add(scaled(point.tick - anchor));
                }
            }
        }
        Moved::Some(notes) => {
            for (point, note) in owned_pressure(clip, notes, track_channel) {
                let start = clip.notes[note.index].start_tick;
                let offset = clip.control_events[point].tick - note.old.start_tick;
                clip.control_events[point].tick = start.saturating_add(scaled(offset));
            }
            sort(clip);
        }
    }
}

/// Plays controllers backwards over `span` along with the notes in it.
pub(super) fn reverse(
    clip: &mut Clip,
    moved: &Moved,
    span: std::ops::Range<u64>,
    track_channel: u8,
    allocate: &mut impl FnMut() -> u64,
) {
    // Each run of points that reverses together: where it lies, where it
    // goes, and its points in playing order.
    let mut runs: Vec<(std::ops::Range<u64>, u64, Vec<usize>)> = Vec::new();
    match moved {
        Moved::Everything => {
            let mut lanes: BTreeMap<_, Vec<usize>> = BTreeMap::new();
            for (index, point) in clip.control_events.iter().enumerate() {
                if span.contains(&point.tick) && !is_setup(point.kind) {
                    lanes
                        .entry((
                            point.kind.order_key(),
                            point.channel.unwrap_or(track_channel),
                        ))
                        .or_default()
                        .push(index);
                }
            }
            runs.extend(
                lanes
                    .into_values()
                    .map(|points| (span.clone(), span.start, points)),
            );
        }
        Moved::Some(notes) => {
            let mut lanes: BTreeMap<usize, (std::ops::Range<u64>, Vec<usize>)> = BTreeMap::new();
            for (point, note) in owned_pressure(clip, notes, track_channel) {
                lanes
                    .entry(note.index)
                    .or_insert_with(|| (note.old.start_tick..note.old.end_tick(), Vec::new()))
                    .1
                    .push(point);
            }
            runs.extend(
                lanes
                    .into_iter()
                    .map(|(note, (from, points))| (from, clip.notes[note].start_tick, points)),
            );
        }
    }
    let mut reversed = Vec::new();
    let mut taken = HashSet::new();
    for (from, to, mut points) in runs {
        points.sort_by_key(|&index| clip.control_events[index].tick);
        let lane = clip.control_events[points[0]];
        let lane_channel = lane.channel.unwrap_or(track_channel);
        let first = lane.value;
        let before = if matches!(moved, Moved::Some(_))
            && matches!(lane.kind, MidiControlKind::PolyPressure(_))
        {
            // This run belongs to one sounding note. A previous note on
            // the same key is not its starting pressure state.
            0
        } else {
            clip.control_events
                .iter()
                .filter(|p| {
                    p.tick < from.start
                        && p.kind == lane.kind
                        && p.channel.unwrap_or(track_channel) == lane_channel
                })
                .max_by_key(|p| p.tick)
                .map(|p| p.value)
                .or_else(|| resting(lane.kind))
                .unwrap_or(first)
        };
        let curve: Vec<(u64, i16)> = points
            .iter()
            .map(|&index| {
                let point = clip.control_events[index];
                (point.tick, point.value)
            })
            .collect();
        let mut ids = points.iter().map(|&index| clip.control_events[index].id);
        // Controller points at or past the exclusive clip/cycle end are not
        // compiled. A generated cleanup must play, otherwise a damper or
        // bend carries into the next clip (or repeat). Place that cleanup at
        // the last playable tick when it would land on or past the edge.
        let playable_end = clip.editable_midi_ticks();
        let cleanup_at =
            if to.saturating_add(from.end - from.start) >= playable_end && to < playable_end {
                from.start.saturating_add(playable_end - 1 - to)
            } else {
                from.end
            };
        let mut steps = mirrored(&curve, &from, before, resting(lane.kind), cleanup_at);
        // A recorded pedal-up (or other known neutral) can sit in the held
        // tail just beyond a crop. Never mirror that offcut into the phrase,
        // but retain its existing safety release at the last playable tick if
        // the reversed steps would otherwise leave the controller engaged.
        if matches!(moved, Moved::Everything)
            && from.end == playable_end
            && let Some(neutral) = resting(lane.kind)
            && steps.last().map_or(before, |&(_, value)| value) != neutral
            && clip.control_events.iter().any(|p| {
                p.tick >= from.end
                    && p.kind == lane.kind
                    && p.channel.unwrap_or(track_channel) == lane_channel
                    && p.value == neutral
            })
        {
            steps.push((cleanup_at, neutral));
        }
        for (tick, value) in steps {
            reversed.push(MidiControlPoint {
                id: ids.next().unwrap_or_else(&mut *allocate),
                tick: to.saturating_add(tick - from.start),
                value,
                ..lane
            });
        }
        taken.extend(points);
    }
    if taken.is_empty() {
        return;
    }
    let mut index = 0;
    clip.control_events.retain(|_| {
        index += 1;
        !taken.contains(&(index - 1))
    });
    clip.control_events.extend(reversed);
    sort(clip);
}

/// A controller holds each value until its next point, so playing it
/// backwards swaps the ends of every held step instead of moving the points.
fn mirrored(
    curve: &[(u64, i16)],
    span: &std::ops::Range<u64>,
    before: i16,
    resting: Option<i16>,
    cleanup_at: u64,
) -> Vec<(u64, i16)> {
    let Some(&(_, last)) = curve.last() else {
        return Vec::new();
    };
    let mut out: Vec<(u64, i16)> = Vec::with_capacity(curve.len() + 1);
    let mut put = |tick: u64, value: i16| match out.last_mut() {
        Some(point) if point.0 == tick => point.1 = value,
        _ => out.push((tick, value)),
    };
    // Already there from before the span: no point needed to say so.
    if last != before || curve[0].0 == span.start {
        put(span.start, last);
    }
    let mut end = last;
    for index in (0..curve.len()).rev() {
        let tick = span.start + (span.end - curve[index].0);
        if tick == span.end {
            break;
        }
        end = if index == 0 {
            before
        } else {
            curve[index - 1].1
        };
        put(tick, end);
    }
    drop(put);
    // A pedal let go (or a bend centred) by the end is still let go after.
    // Do not overwrite a reversed step landing at the same boundary tick:
    // keep it immediately before the release.
    if resting == Some(last) && end != last {
        out.push((cleanup_at, last));
    }
    out
}

/// Key pressure inside a moved note, paired with that note. Pressure that
/// another note of the same key could claim is left alone.
fn owned_pressure<'a>(
    clip: &Clip,
    notes: &'a [MovedNote],
    track_channel: u8,
) -> Vec<(usize, &'a MovedNote)> {
    if !clip
        .control_events
        .iter()
        .any(|p| matches!(p.kind, MidiControlKind::PolyPressure(_)))
    {
        return Vec::new();
    }
    /// A note's start and end, and the note itself if it moved.
    type Span<'a> = (u64, u64, Option<&'a MovedNote>);
    let mut keys: HashMap<(u8, u8), Vec<Span>> = HashMap::new();
    let moved: HashSet<usize> = notes.iter().map(|note| note.index).collect();
    for note in notes {
        let old = &note.old;
        keys.entry((old.pitch, old.channel.unwrap_or(track_channel)))
            .or_default()
            .push((old.start_tick, old.end_tick(), Some(note)));
    }
    for (index, note) in clip.notes.iter().enumerate() {
        if !moved.contains(&index) {
            keys.entry((note.pitch, note.channel.unwrap_or(track_channel)))
                .or_default()
                .push((note.start_tick, note.end_tick(), None));
        }
    }
    clip.control_events
        .iter()
        .enumerate()
        .filter_map(|(index, point)| {
            let MidiControlKind::PolyPressure(pitch) = point.kind else {
                return None;
            };
            let mut owners = keys
                .get(&(pitch, point.channel.unwrap_or(track_channel)))?
                .iter()
                .filter(|(start, end, _)| (*start..*end).contains(&point.tick));
            let owner = owners.next()?.2;
            owners.next().is_none().then_some(())?;
            Some((index, owner?))
        })
        .collect()
}

/// Pair each uniquely owned pressure point with its move slot and original
/// tick offset, before mutating ANY of the original note gates.
fn start_pressure_pairs(
    clip: &Clip,
    indices: impl Iterator<Item = usize>,
    track_channel: u8,
) -> Vec<(usize, usize, u64)> {
    let moved: Vec<_> = indices
        .map(|index| MovedNote {
            old: clip.notes[index],
            index,
        })
        .collect();
    let slots: HashMap<_, _> = moved
        .iter()
        .enumerate()
        .map(|(slot, note)| (note.index, slot))
        .collect();
    owned_pressure(clip, &moved, track_channel)
        .into_iter()
        .map(|(point, note)| {
            (
                point,
                slots[&note.index],
                clip.control_events[point].tick - note.old.start_tick,
            )
        })
        .collect()
}

fn place_start_pressure(
    clip: &mut Clip,
    accepted: &[(usize, u64)],
    pairs: Vec<(usize, usize, u64)>,
) {
    let mut changed = false;
    for (point, slot, offset) in pairs {
        let target = accepted[slot].1.saturating_add(offset);
        if clip.control_events[point].tick != target {
            clip.control_events[point].tick = target;
            changed = true;
        }
    }
    if changed {
        sort(clip);
    }
}

pub(super) fn move_start_pressure(clip: &mut Clip, accepted: &[(usize, u64)], ch: u8) {
    let pairs = start_pressure_pairs(clip, accepted.iter().map(|&(index, _)| index), ch);
    place_start_pressure(clip, accepted, pairs);
}

/// An explicit edit may move multiple notes in time and pitch at once.
/// Resolve every point on the input voicing, not on a partially edited passage.
pub(super) fn edit_note_pressure(clip: &mut Clip, edits: &[(usize, MidiNote)], channel: u8) {
    if !edits.iter().any(|(i, n)| {
        let old = &clip.notes[*i];
        old.start_tick != n.start_tick
            || old.pitch != n.pitch
            || n.duration_ticks < old.duration_ticks
    }) || !clip
        .control_events
        .iter()
        .any(|p| matches!(p.kind, MidiControlKind::PolyPressure(_)))
    {
        return;
    }
    let pairs = start_pressure_pairs(clip, edits.iter().map(|&(i, _)| i), channel);
    for (point, slot, offset) in pairs {
        let (index, dst) = edits[slot];
        // Fit pressure inside a shortened gate, preserving relative timing.
        // Lengthening a note leaves the recorded offsets unchanged.
        let old_len = clip.notes[index].duration_ticks;
        let offset = if dst.duration_ticks < old_len {
            (u128::from(offset) * u128::from(dst.duration_ticks) / u128::from(old_len)) as u64
        } else {
            offset
        };
        let p = &mut clip.control_events[point];
        p.tick = dst.start_tick.saturating_add(offset);
        p.kind = MidiControlKind::PolyPressure(dst.pitch);
    }
    sort(clip);
}

/// A strum keeps the release fixed, unlike Humanize. Rescale a key's own
/// performance into its shortened gate rather than putting an attack accent
/// before NoteOn. Do not move pressure across a cropped pass or cycle edge.
pub(super) fn strum_pressure(
    clip: &mut Clip,
    shifts: &[(usize, u64)],
    track_channel: u8,
    first_release: impl Fn(&MidiNote) -> u64,
) {
    if shifts.is_empty() || clip.control_events.is_empty() {
        return;
    }
    let mut changed = false;
    for (point, slot, offset) in
        start_pressure_pairs(clip, shifts.iter().map(|&(index, _)| index), track_channel)
    {
        let (index, new_start) = shifts[slot];
        let old = &clip.notes[index];
        let end = first_release(old);
        let old_gate = end - old.start_tick;
        if offset >= old_gate {
            // Later, unaffected portion of a longer pass, or a hidden point.
            continue;
        }
        let relative = u128::from(offset) * u128::from(end - new_start) / u128::from(old_gate);
        let new_tick = new_start + relative as u64; // relative < end - new_start.
        changed |= new_tick != clip.control_events[point].tick;
        clip.control_events[point].tick = new_tick;
    }
    if changed {
        sort(clip);
    }
}

/// Humanize may delay a note that rings past the cycle end, or advance a
/// note across a partial last repeat. Keep each *played* pressure occurrence
/// with it: constrain that note's random start rather than losing an event or
/// inventing another repetition. Already-hidden events remain untouched.
pub(super) fn humanize_start_pressure(clip: &mut Clip, accepted: &mut [(usize, u64)], ch: u8) {
    let end = clip.editable_midi_ticks();
    let tail = if clip.looped {
        clip.length_ticks % clip.loop_cycle_ticks()
    } else {
        0
    };
    let mut pairs = start_pressure_pairs(clip, accepted.iter().map(|&(index, _)| index), ch);
    pairs.retain(|&(point, _, _)| clip.control_events[point].tick < end);
    for &(point, slot, offset) in &pairs {
        let target = &mut accepted[slot].1;
        *target = (*target).min(end.saturating_sub(1).saturating_sub(offset));
        if tail > 0 && tail < end {
            if clip.control_events[point].tick < tail {
                *target = (*target).min(tail.saturating_sub(1).saturating_sub(offset));
            } else {
                *target = (*target).max(tail.saturating_sub(offset));
            }
        }
    }
    place_start_pressure(clip, accepted, pairs);
}

fn sort(clip: &mut Clip) {
    clip.control_events.sort_by_key(|p| p.dispatch_key());
}

/// Only explicitly observed, repeatable channel-wide expression. RPN,
/// NRPN, trigger messages and per-key pressure are not safe join state.
fn safe_expression(kind: MidiControlKind) -> bool {
    matches!(
        kind,
        MidiControlKind::PitchBend
            | MidiControlKind::ChannelPressure
            | MidiControlKind::ControlChange(1 | 7 | 10 | 11 | 64 | 66 | 67 | 74)
    )
}

/// Difference between two known receiver contexts, ordered just before
/// authored events on the destination boundary. Do not guess an unknown
/// bank selector (or unknown expression value), or resend a Program Change
/// merely to restore a pending bank. Histories are in playback order.
fn copy_join_setup(
    track_channel: u8,
    current: &[MidiControlPoint],
    desired: &[MidiControlPoint],
    authored: &[MidiControlPoint],
    channels: &BTreeSet<u8>,
) -> Vec<MidiControlPoint> {
    use super::clip::bank_prefix;
    use MidiControlKind::{ControlChange as C, ProgramChange as P};
    let channel = |p: &MidiControlPoint| p.channel.unwrap_or(track_channel);
    let key = |p: &MidiControlPoint| (channel(p), p.kind.order_key());
    let authored_keys: BTreeSet<_> = authored.iter().map(key).collect();
    let old_banks = bank_prefix(current, &[], track_channel);
    let new_banks = bank_prefix(desired, &[], track_channel);
    let mut setup = Vec::new();
    let selected = |state: &[(MidiControlKind, i16)]| {
        state
            .iter()
            .position(|p| p.0 == P)
            .map(|i| state[..=i].to_vec())
            .unwrap_or_default()
    };
    for &ch in channels {
        let signature = |points: &[MidiControlPoint]| {
            points
                .iter()
                .filter(|p| channel(p) == ch)
                .map(|p| (p.kind, p.value))
                .collect::<Vec<_>>()
        };
        let old = signature(&old_banks);
        let new = signature(&new_banks);
        if old == new {
            continue;
        }
        let (old_selected, new_selected) = (selected(&old), selected(&new));
        // If a destination previously set a bank component which was never
        // observed at the source's latched program, replaying the old PC
        // would select an unknown patch. Preserve only observed pending
        // selectors in that case. An authored PC at the boundary must win.
        let observed_selection = [C(0), C(32)].into_iter().all(|kind| {
            !old.iter().any(|p| p.0 == kind) || new_selected.iter().any(|p| p.0 == kind)
        });
        if !new_selected.is_empty()
            && old_selected != new_selected
            && observed_selection
            && !authored_keys.contains(&(ch, P.order_key()))
        {
            setup.extend(new_banks.iter().filter(|p| channel(p) == ch).copied());
        } else {
            for kind in [C(0), C(32)] {
                if let Some(p) = new_banks
                    .iter()
                    .rev()
                    .find(|p| channel(p) == ch && p.kind == kind)
                    && old.iter().rev().find(|p| p.0 == kind).map(|p| p.1) != Some(p.value)
                {
                    setup.push(*p);
                }
            }
        }
    }
    let previous: BTreeMap<_, _> = current
        .iter()
        .filter(|p| safe_expression(p.kind))
        .map(|p| (key(p), p.value))
        .collect();
    let target: BTreeMap<_, _> = desired
        .iter()
        .filter(|p| safe_expression(p.kind) && channels.contains(&channel(p)))
        .map(|p| (key(p), *p))
        .collect();
    for (k, p) in target {
        if !authored_keys.contains(&k) && previous.get(&k).copied() != Some(p.value) {
            setup.push(p);
        }
    }
    for p in &mut setup {
        p.tick = 0;
    }
    setup.sort_by_key(|p| p.dispatch_key());
    setup
}

/// A new synthesized entry must not create a state change we cannot
/// restore at the original destination. Unknown original receiver setup is
/// not a licence to invent a default program, bank or expression value.
fn protect_unknown_resume(
    track_channel: u8,
    entry: &mut Vec<MidiControlPoint>,
    current: &[MidiControlPoint],
    authored: &[MidiControlPoint],
    resume_channels: &BTreeSet<u8>,
) {
    use super::clip::bank_prefix;
    use MidiControlKind::{ControlChange as C, ProgramChange as P};
    let channel = |p: &MidiControlPoint| p.channel.unwrap_or(track_channel);
    let key = |p: &MidiControlPoint| (channel(p), p.kind.order_key());
    let known_current = current.iter().map(key).collect::<BTreeSet<_>>();
    // A bank selector authored *after* the first ProgramChange on `ch` does
    // not protect that earlier ProgramChange from latching whatever bank
    // `entry` leaves behind.
    let authored_before_pc = |ch: u8, kind: MidiControlKind| -> bool {
        authored
            .iter()
            .filter(|p| channel(p) == ch)
            .take_while(|p| p.kind != P)
            .any(|p| p.kind == kind)
    };
    let known_non_bank_authored = authored
        .iter()
        .filter(|p| !p.kind.is_bank_program())
        .map(key)
        .collect::<BTreeSet<_>>();
    let banks = bank_prefix(current, &[], track_channel);
    let mut unsafe_banks = BTreeSet::new();
    for &ch in resume_channels {
        let selected = banks
            .iter()
            .filter(|p| channel(p) == ch)
            .take_while(|p| p.kind != P)
            .map(|p| p.kind)
            .collect::<Vec<_>>();
        let has_program =
            |points: &[MidiControlPoint]| points.iter().any(|p| channel(p) == ch && p.kind == P);
        let entry_program = has_program(entry);
        let authored_program = has_program(authored);
        if entry_program && !has_program(&banks) && !authored_program {
            unsafe_banks.insert(ch);
        }
        for kind in [C(0), C(32)] {
            if !entry.iter().any(|p| channel(p) == ch && p.kind == kind) {
                continue;
            }
            let authored_selector = authored_before_pc(ch, kind);
            let known_selector =
                known_current.contains(&(ch, kind.order_key())) || authored_selector;
            if !known_selector
                || (entry_program && !authored_program && !selected.contains(&kind))
                || (authored_program
                    && !authored_selector
                    && !banks.iter().any(|p| channel(p) == ch && p.kind == kind))
            {
                unsafe_banks.insert(ch);
            }
        }
    }
    entry.retain(|p| {
        !resume_channels.contains(&channel(p))
            || if p.kind.is_bank_program() {
                !unsafe_banks.contains(&channel(p))
            } else {
                known_current.contains(&key(p)) || known_non_bank_authored.contains(&key(p))
            }
    });
}

/// Rebuild the setup for the old performance when a recording ends
/// before the clip's bar padding. Use the same limits as time edits.
pub(super) fn punch_out_setup(
    track: &Track,
    recording: u64,
    from: u64,
    resume: u64,
    channels: &BTreeSet<u8>,
) -> Vec<MidiControlPoint> {
    if channels.is_empty() {
        return Vec::new();
    }
    let mut old = Vec::new();
    let mut current = Vec::new();
    let mut edge = Vec::new();
    let mut budget = MAX_COMPILED_CONTROL_EVENTS;
    for clip in track
        .clips
        .iter()
        .filter(|c| !c.muted && c.start_tick <= resume)
    {
        for (point, local) in clip.iter_control_occurrences() {
            let tick = clip.start_tick.saturating_add(local);
            if tick > resume || !(point.kind.is_bank_program() || safe_expression(point.kind)) {
                continue;
            }
            if budget == 0 {
                return Vec::new();
            }
            budget -= 1;
            let p = MidiControlPoint { tick, ..*point };
            if tick == resume {
                edge.push(p);
                continue;
            }
            if clip.id != recording {
                old.push(p);
            }
            // Patterns play through the punch. Other old clips only
            // contribute events outside the recorded span.
            if clip.id == recording || clip.pattern.is_some() || tick < from {
                current.push(p);
            }
        }
    }
    old.sort_by_key(|p| p.dispatch_key());
    current.sort_by_key(|p| p.dispatch_key());
    copy_join_setup(track.midi_output_channel, &current, &old, &edge, channels)
}

/// The inserted copy must hear the source's known state and the displaced
/// destination must resume its own. Clip-local split chase alone misses
/// setup placed in separate earlier clips. Work is bounded across tracks;
/// a safe-mode over-budget song must not infer from an incomplete history.
pub(super) fn copy_time_setups(
    track: &Track,
    start: u64,
    end: u64,
    dest: u64,
    _work: &mut usize,
) -> (Vec<MidiControlPoint>, Vec<MidiControlPoint>) {
    let none = || (Vec::new(), Vec::new());
    // Skip only freezes that copy_time_to / insert_time preserve.
    // Freezes overlapping [start, end) or straddling `dest` are invalidated,
    // exposing the underlying MIDI clips again.
    if track.frozen.as_ref().is_some_and(|c| {
        let overlaps_source = c.start_tick < end && c.end_tick() > start;
        let straddles_dest = c.start_tick < dest && c.end_tick() > dest;
        !overlaps_source && !straddles_dest
    }) || !track.clips.iter().any(|c| {
        !c.muted
            && c.control_events
                .iter()
                .any(|p| p.kind.is_bank_program() || safe_expression(p.kind))
    }) {
        return none();
    }
    let chan = track.midi_output_channel;
    let channel = |p: &MidiControlPoint| p.channel.unwrap_or(chan);
    let mut history = Vec::new();
    let limit = end.max(dest);
    let mut control_work = MAX_COMPILED_CONTROL_EVENTS;
    for c in track
        .clips
        .iter()
        .filter(|c| !c.muted && c.start_tick <= limit)
    {
        if !c
            .control_events
            .iter()
            .any(|p| p.kind.is_bank_program() || safe_expression(p.kind))
        {
            continue;
        }
        for (p, local) in c.iter_control_occurrences() {
            let tick = c.start_tick.saturating_add(local);
            if tick <= limit && (p.kind.is_bank_program() || safe_expression(p.kind)) {
                let Some(left) = control_work.checked_sub(1) else {
                    return none();
                };
                control_work = left;
                history.push(MidiControlPoint { tick, ..*p });
            }
        }
    }
    if history.is_empty() {
        return none();
    }
    history.sort_by_key(|p| p.dispatch_key());
    let source = history.partition_point(|p| p.tick < start);
    let finish = history.partition_point(|p| p.tick < end);
    let destination = history.partition_point(|p| p.tick < dest);
    let source_edge = history.partition_point(|p| p.tick <= start);
    let dest_edge = history.partition_point(|p| p.tick <= dest);
    let src_span = &history[source..finish];
    let mut note_work = MAX_COMPILED_NOTE_EVENTS;
    let note_channels = |from: u64, to: u64, work: &mut usize| -> Option<BTreeSet<u8>> {
        let mut channels = BTreeSet::new();
        for c in track.clips.iter().filter(|c| {
            !c.muted && c.start_tick < to && c.start_tick.saturating_add(c.length_ticks) > from
        }) {
            for (n, _, _) in c.note_occurrences_in(
                from.saturating_sub(c.start_tick),
                to.saturating_sub(c.start_tick).min(c.length_ticks),
            ) {
                *work = work.checked_sub(1)?;
                channels.insert(n.channel.unwrap_or(chan));
                if channels.len() >= 16 {
                    return Some(channels);
                }
            }
        }
        Some(channels)
    };
    let Some(mut source_channels) = note_channels(start, end, &mut note_work) else {
        return none();
    };
    source_channels.extend(src_span.iter().map(channel));
    if source_channels.is_empty() {
        return none();
    }
    let Some(mut resume_channels) = note_channels(dest, u64::MAX, &mut note_work) else {
        return none();
    };
    resume_channels.retain(|ch| source_channels.contains(ch));
    let current = &history[..destination];
    let mut entry = copy_join_setup(
        chan,
        current,
        &history[..source],
        &history[source..source_edge],
        &source_channels,
    );
    protect_unknown_resume(
        chan,
        &mut entry,
        current,
        &history[destination..dest_edge],
        &resume_channels,
    );
    // Project the actual entry setup and copied authored messages in their
    // dispatch order. This also leaves an unknown/unobserved bank alone.
    let mut projected = current.to_vec();
    projected.extend(entry.iter().copied());
    projected.extend(src_span.iter().copied());
    let resume = copy_join_setup(
        chan,
        &projected,
        current,
        &history[destination..dest_edge],
        &resume_channels,
    );
    (entry, resume)
}

/// Move rotates two adjacent spans. At ALL THREE joins, the incoming music
/// must hear its own channel setup, even when it lived in another clip. Use
/// the draft *after* splitting so a generated split chase or a user's point
/// at the seam takes precedence over any additional inferred setup.
pub(super) fn move_time_setups(
    original: &Track,
    moved: &Track,
    a: u64,
    b: u64,
    c: u64,
) -> Vec<(u64, Vec<MidiControlPoint>)> {
    let eligible = |p: &MidiControlPoint| p.kind.is_bank_program() || safe_expression(p.kind);
    if !original
        .clips
        .iter()
        .any(|clip| !clip.muted && clip.start_tick <= c && clip.control_events.iter().any(eligible))
    {
        return Vec::new();
    }
    // The caller validates the original and rotated project event budgets
    // before enumeration. Read effective occurrences, not hidden takes or
    // trimmed/muted points. Stable sort preserves bank/program wire order.
    let history = |track: &Track| {
        let mut points = Vec::new();
        for clip in track
            .clips
            .iter()
            .filter(|clip| !clip.muted && clip.start_tick <= c)
        {
            for (point, local) in clip.iter_control_occurrences() {
                let tick = clip.start_tick.saturating_add(local);
                if tick <= c && eligible(point) {
                    points.push(MidiControlPoint { tick, ..*point });
                }
            }
        }
        points.sort_by_key(|p| p.dispatch_key());
        points
    };
    let before = history(original);
    if before.is_empty() {
        return Vec::new();
    }
    let after = history(moved);
    let chan = original.midi_output_channel;
    let old_starts = [b, a, c];
    let starts = [a, a + (c - b), c];
    let mut channels: [BTreeSet<u8>; 3] = Default::default();
    let mut observe = |t, ch| {
        if let Some(i) = starts.partition_point(|&start| start <= t).checked_sub(1) {
            channels[i].insert(ch);
        }
    };
    for clip in moved.clips.iter().filter(|c| !c.muted) {
        if clip.start_tick.saturating_add(clip.length_ticks) <= a {
            continue;
        }
        for (note, _, t, _) in clip.iter_note_occurrences() {
            observe(
                clip.start_tick.saturating_add(t),
                note.channel.unwrap_or(chan),
            );
        }
        for (p, t) in clip.iter_control_occurrences() {
            if eligible(p) {
                observe(clip.start_tick.saturating_add(t), p.channel.unwrap_or(chan));
            }
        }
    }
    let desired = old_starts.map(|tick| &before[..before.partition_point(|p| p.tick < tick)]);
    let edge = starts.map(|tick| {
        &after[after.partition_point(|p| p.tick < tick)..after.partition_point(|p| p.tick <= tick)]
    });
    let mut projected = Vec::new();
    let mut read = 0;
    let mut joins = Vec::new();
    for i in 0..3 {
        let at = after.partition_point(|p| p.tick < starts[i]);
        projected.extend_from_slice(&after[read..at]);
        read = at;
        let mut setup = copy_join_setup(chan, &projected, desired[i], edge[i], &channels[i]);
        // Never inject setup on an in-use channel if a later seam has no
        // observed context to restore. In particular don't manufacture bank
        // zero, program zero, or arbitrary CC defaults at a former song start.
        for later in i + 1..3 {
            protect_unknown_resume(
                chan,
                &mut setup,
                desired[later],
                edge[later],
                &channels[later],
            );
        }
        if !setup.is_empty() {
            projected.extend_from_slice(&setup);
            joins.push((starts[i], setup));
        }
    }
    joins
}

/// Known channel-wide state which must survive a destructive ripple cut.
/// Unlike a trim of one clip, a deleted section can contain an entire setup
/// clip, and the next ordinary clip can depend on its latched state. Return a
/// small, explicit setup sequence for the new join, before authored events
/// at that boundary. This is not a replay of arbitrary MIDI commands.
pub(super) fn ripple_cut_setup(
    track: &Track,
    start: u64,
    end: u64,
    _work: &mut usize,
) -> Vec<MidiControlPoint> {
    use super::clip::bank_prefix;
    use std::collections::BTreeSet;
    let channel = |p: &MidiControlPoint| p.channel.unwrap_or(track.midi_output_channel);
    let key = |p: &MidiControlPoint| (channel(p), p.kind.order_key());
    // A freeze wholly before/after the cut remains the playback source;
    // don't spend the active MIDI scan budget on it. A straddled freeze is
    // later invalidated by delete_time, so its source state may need care.
    if track
        .frozen
        .as_ref()
        .is_some_and(|c| c.end_tick() <= start || c.start_tick >= end)
    {
        return Vec::new();
    }
    // A pedal can hold an earlier note even if there is no later attack.
    let later_notes = track
        .clips
        .iter()
        .filter(|c| !c.muted && c.start_tick.saturating_add(c.length_ticks) > end)
        .any(|c| {
            c.note_occurrences_in(end.saturating_sub(c.start_tick), c.length_ticks)
                .next()
                .is_some()
        });
    // Match the compiler's stable same-tick order, including bank messages
    // from different clips and explicit/track-following channel spellings.
    // Bound each track independently so unrelated CCs on early tracks
    // cannot starve later tracks' setup restoration.
    let mut control_work = MAX_COMPILED_CONTROL_EVENTS;
    let mut history = Vec::new();
    for c in track
        .clips
        .iter()
        .filter(|c| !c.muted && c.start_tick <= end)
    {
        if !c
            .control_events
            .iter()
            .any(|p| p.kind.is_bank_program() || safe_expression(p.kind))
        {
            continue;
        }
        for (p, local) in c.iter_control_occurrences() {
            let tick = c.start_tick.saturating_add(local);
            if tick <= end && (p.kind.is_bank_program() || safe_expression(p.kind)) {
                let Some(remaining) = control_work.checked_sub(1) else {
                    return Vec::new();
                };
                control_work = remaining;
                history.push(MidiControlPoint { tick, ..*p });
            }
        }
    }
    if !history.iter().any(|p| (start..end).contains(&p.tick)) {
        return Vec::new();
    }
    history.sort_by_key(|p| p.dispatch_key());
    let left = history.partition_point(|p| p.tick < start);
    let resume = history.partition_point(|p| p.tick < end);
    let before = &history[..left];
    let at_end = &history[..resume];
    let authored: Vec<_> = history[resume..]
        .iter()
        .map(|p| MidiControlPoint { tick: 0, ..*p })
        .collect();
    let authored_keys: BTreeSet<_> = authored.iter().map(key).collect();
    if !later_notes {
        let mut held = BTreeSet::new();
        for p in before
            .iter()
            .filter(|p| matches!(p.kind, MidiControlKind::ControlChange(64 | 66)))
        {
            if p.value >= 64 {
                held.insert(key(p));
            } else {
                held.remove(&key(p));
            }
        }
        // Release the held voices once. Explicit pedal messages at the
        // surviving boundary already take precedence.
        return history[left..resume]
            .iter()
            .filter(|p| p.value < 64 && !authored_keys.contains(&key(p)) && held.remove(&key(p)))
            .map(|p| MidiControlPoint { tick: 0, ..*p })
            .collect();
    }
    let mut setup = Vec::new();

    // A deleted program change may have selected a bank, then a later
    // selector may have prepared a different pending bank. Restore the
    // selected bank/PC/pending protocol in that precise order. A pending-
    // only change doesn't warrant replaying the sounding program.
    let affected_banks: BTreeSet<_> = history[left..resume]
        .iter()
        .filter(|p| p.kind.is_bank_program())
        .map(channel)
        .collect();
    if !affected_banks.is_empty() {
        let previous = bank_prefix(before, &[], track.midi_output_channel);
        let desired = bank_prefix(at_end, &[], track.midi_output_channel);
        let edge = bank_prefix(at_end, &authored, track.midi_output_channel);
        for ch in affected_banks {
            let state = |points: &[MidiControlPoint]| {
                points
                    .iter()
                    .filter(|p| channel(p) == ch)
                    .map(|p| (p.kind, p.value))
                    .collect::<Vec<_>>()
            };
            let selected = |points: &[(MidiControlKind, i16)]| {
                points
                    .iter()
                    .position(|p| p.0 == MidiControlKind::ProgramChange)
                    .map(|i| points[..=i].to_vec())
                    .unwrap_or_default()
            };
            let old = state(&previous);
            let new = state(&desired);
            if old == new {
                continue;
            }
            if selected(&old) != selected(&new) {
                // `bank_prefix` omits the old PC if the surviving boundary
                // has one of its own; that PC will latch the restored bank.
                setup.extend(edge.iter().filter(|p| channel(p) == ch).copied());
            } else {
                for kind in [
                    MidiControlKind::ControlChange(0),
                    MidiControlKind::ControlChange(32),
                ] {
                    if let Some(p) = desired
                        .iter()
                        .rev()
                        .find(|p| channel(p) == ch && p.kind == kind)
                        && old.iter().rev().find(|x| x.0 == kind).map(|x| x.1) != Some(p.value)
                    {
                        setup.push(*p);
                    }
                }
            }
        }
    }
    let previous: BTreeMap<_, _> = before
        .iter()
        .filter(|p| safe_expression(p.kind))
        .map(|p| (key(p), p.value))
        .collect();
    let removed: BTreeMap<_, _> = history[left..resume]
        .iter()
        .filter(|p| safe_expression(p.kind))
        .map(|p| (key(p), *p))
        .collect();
    for (k, p) in removed {
        // In particular, a removed explicit neutral bend/pedal release
        // matters just as much as a non-neutral expression value.
        if !authored_keys.contains(&k) && previous.get(&k).copied() != Some(p.value) {
            setup.push(p);
        }
    }
    for p in &mut setup {
        p.tick = 0;
    }
    setup.sort_by_key(|p| p.dispatch_key());
    setup
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUSTAIN: MidiControlKind = MidiControlKind::ControlChange(64);

    fn clip() -> (Project, u64, u64) {
        let mut project = Project::default();
        project.tracks.clear();
        let track = project.add_track("Keys").unwrap();
        let clip = project.add_clip(track, "Song", 0, 7_680).unwrap();
        (project, track, clip)
    }

    fn points(project: &Project, track: u64, clip: u64, kind: MidiControlKind) -> Vec<(u64, i16)> {
        project
            .clip(track, clip)
            .unwrap()
            .control_events
            .iter()
            .filter(|p| p.kind == kind)
            .map(|p| (p.tick, p.value))
            .collect()
    }

    /// What a controller reads at `tick` when played.
    fn value_at(points: &[(u64, i16)], tick: u64, before: i16) -> i16 {
        points
            .iter()
            .rfind(|(at, _)| *at <= tick)
            .map_or(before, |p| p.1)
    }

    #[test]
    fn selective_scale_resolves_channel_alias_and_leaves_shared_pressure() {
        let (mut p, t, c) = clip();
        p.track_mut(t).unwrap().midi_output_channel = 3;
        let a = p.add_note(t, c, 64, 90, 120, 1200).unwrap();
        p.add_note_with_channel(t, c, 64, 68, 600, 300, Some(3))
            .unwrap();
        let b = p
            .add_note_with_channel(t, c, 69, 91, 1920, 960, Some(3))
            .unwrap();
        let one = p
            .add_control_point_with_channel(
                t,
                c,
                MidiControlKind::PolyPressure(64),
                430,
                110,
                Some(3),
            )
            .unwrap();
        let shared = p
            .add_control_point(t, c, MidiControlKind::PolyPressure(64), 700, 88)
            .unwrap();
        let two = p
            .add_control_point(t, c, MidiControlKind::PolyPressure(69), 2200, 115)
            .unwrap();
        p.scale_notes_time(t, c, &[a, b], 1, 2);
        let clip = p.clip(t, c).unwrap();
        for (id, tick, ch) in [(one, 275, Some(3)), (shared, 700, None), (two, 1160, None)] {
            let point = clip.control_events.iter().find(|e| e.id == id).unwrap();
            assert_eq!((point.tick, point.channel), (tick, ch));
        }
    }

    #[test]
    fn reverse_uses_played_gates_and_keeps_trimmed_guide_data() {
        let (mut p, t, c) = clip();
        let a = p.add_note(t, c, 67, 92, 100, 230).unwrap();
        let b = p.add_note(t, c, 63, 95, 700, 500).unwrap();
        let guide = p.add_note(t, c, 84, 113, 1400, 90).unwrap();
        let cc = MidiControlKind::ControlChange(11);
        p.add_control_point(t, c, cc, 220, 47).unwrap();
        p.add_control_point(t, c, cc, 800, 127).unwrap();
        p.add_control_point(t, c, cc, 1330, 18).unwrap();
        p.resize_clip(t, c, 1000);
        let original = p.clone();
        let check = |project: &Project, id| {
            let n = project
                .clip(t, c)
                .unwrap()
                .notes
                .iter()
                .find(|n| n.id == id)
                .unwrap();
            (n.start_tick, n.duration_ticks)
        };
        assert_eq!(p.reverse_notes(t, c, &[]), 2);
        assert_eq!(check(&p, a), (770, 230));
        assert_eq!(check(&p, b), (100, 300));
        assert_eq!(check(&p, guide), check(&original, guide));
        assert_eq!(value_at(&points(&p, t, c, cc), 500, 127), 47);
        assert_eq!(value_at(&points(&p, t, c, cc), 900, 127), 127);
        assert!(points(&p, t, c, cc).contains(&(1330, 18)));
        // The retained third voice still reappears unchanged when the crop is opened.
        p.resize_clip(t, c, 2000);
        assert_eq!(check(&p, guide), (1400, 90));
        let mut hidden_only = original.clone();
        assert_eq!(hidden_only.reverse_notes(t, c, &[guide]), 0);
        assert_eq!(hidden_only, original);
    }

    #[test]
    fn reversing_a_clipped_hold_keeps_both_its_edge_release_and_offcut() {
        let (mut p, t, c) = clip();
        p.add_note(t, c, 63, 100, 120, 1200).unwrap();
        p.add_control_point(t, c, SUSTAIN, 120, 127).unwrap();
        let off = p.add_control_point(t, c, SUSTAIN, 1200, 0).unwrap();
        p.resize_clip(t, c, 960);
        p.reverse_notes(t, c, &[]);
        assert_eq!(points(&p, t, c, SUSTAIN), [(120, 127), (959, 0), (1200, 0)]);
        assert!(
            p.clip(t, c)
                .unwrap()
                .control_events
                .iter()
                .any(|p| p.id == off && p.tick == 1200)
        );
    }

    #[test]
    fn cropped_pedal_release_at_or_after_note_off_still_plays() {
        for off in [1319, 1320, 1321] {
            let (mut p, t, c) = clip();
            p.add_note(t, c, 63, 100, 120, 1200).unwrap();
            p.add_control_point(t, c, SUSTAIN, 120, 127).unwrap();
            p.add_control_point(t, c, SUSTAIN, off, 0).unwrap();
            p.resize_clip(t, c, 960);
            p.reverse_notes(t, c, &[]);
            assert_eq!(points(&p, t, c, SUSTAIN), [(120, 127), (959, 0), (off, 0)]);
        }
    }

    #[test]
    fn shortened_note_keeps_its_own_pressure() {
        let (mut p, t, c) = clip();
        p.add_note(t, c, 60, 100, 0, 480).unwrap();
        p.add_note(t, c, 62, 100, 720, 240).unwrap();
        p.add_control_point(t, c, MidiControlKind::PolyPressure(60), 360, 100)
            .unwrap();
        let mut edit = p.clip(t, c).unwrap().notes[0];
        edit.start_tick = 480;
        edit.pitch = 62;
        edit.duration_ticks = 120;
        p.update_notes(t, c, &[edit]);
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(62)),
            [(570, 100)]
        );
        edit.duration_ticks = 60;
        p.update_notes(t, c, &[edit]);
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(62)),
            [(525, 100)]
        );
    }

    #[test]
    fn partial_reverse_keeps_hidden_pressure_and_unselected_voices() {
        let (mut p, t, c) = clip();
        let a = p.add_note(t, c, 67, 90, 100, 230).unwrap();
        let b = p.add_note(t, c, 63, 95, 700, 500).unwrap();
        p.add_note(t, c, 45, 62, 140, 580).unwrap();
        let press = MidiControlKind::PolyPressure(63);
        p.add_control_point(t, c, press, 850, 76).unwrap();
        p.add_control_point(t, c, press, 1150, 14).unwrap();
        p.add_control_point(t, c, SUSTAIN, 360, 127).unwrap();
        p.resize_clip(t, c, 1000);
        assert_eq!(p.reverse_notes(t, c, &[a, b]), 2);
        assert_eq!(points(&p, t, c, press), [(100, 76), (250, 0), (1150, 14)]);
        assert_eq!(points(&p, t, c, SUSTAIN), [(360, 127)]);
    }

    #[test]
    fn selective_reverse_mirrors_effective_channel_pressure_not_the_previous_note() {
        let (mut p, t, c) = clip();
        p.track_mut(t).unwrap().midi_output_channel = 3;
        p.add_note(t, c, 75, 80, 0, 120).unwrap();
        let prior = p
            .add_control_point(t, c, MidiControlKind::PolyPressure(75), 60, 71)
            .unwrap();
        let a = p
            .add_note_with_channel(t, c, 75, 94, 200, 1000, Some(3))
            .unwrap();
        let b = p.add_note(t, c, 71, 82, 1940, 730).unwrap();
        p.add_note(t, c, 73, 88, 3450, 920).unwrap();
        p.add_control_point(t, c, MidiControlKind::PolyPressure(75), 500, 113)
            .unwrap();
        assert_eq!(p.reverse_notes(t, c, &[a, b]), 2);
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(75)),
            [(60, 71), (1670, 113), (2370, 0)]
        );
        assert_eq!(p.clip(t, c).unwrap().control_events[0].id, prior);
    }

    #[test]
    fn reversed_pedal_release_plays_at_the_clip_and_each_loop_boundary() {
        let (mut p, t, c) = clip();
        p.resize_clip(t, c, 3840);
        p.add_note(t, c, 60, 100, 0, 960).unwrap();
        p.add_note(t, c, 64, 100, 2880, 960).unwrap();
        p.add_control_point(t, c, SUSTAIN, 0, 127).unwrap();
        p.add_control_point(t, c, SUSTAIN, 1920, 0).unwrap();
        let mut looped = p.clone();
        looped.set_clip_looped(t, c, true);
        looped.resize_clip(t, c, 7680);
        for (q, expected) in [(&mut p, vec![3839]), (&mut looped, vec![3839, 7679])] {
            q.reverse_notes(t, c, &[]);
            assert_eq!(points(q, t, c, SUSTAIN), [(0, 0), (1920, 127), (3839, 0)]);
            let release = q
                .compile_sequence()
                .control_events
                .iter()
                .filter(|e| e.kind == SUSTAIN && e.value == 0 && e.tick % 3840 != 0)
                .map(|e| e.tick)
                .collect::<Vec<_>>();
            assert_eq!(release, expected);
        }
    }

    #[test]
    fn half_and_double_speed_take_pedal_and_bend_with_the_whole_clip() {
        let (mut p, t, c) = clip();
        for start in [480, 1_440, 2_400] {
            p.add_note(t, c, 60, 100, start, 480).unwrap();
        }
        for (kind, tick, value) in [
            (SUSTAIN, 0, 127), // before the first note: stays
            (SUSTAIN, 1_440, 0),
            (SUSTAIN, 1_500, 127),
            (SUSTAIN, 2_940, 0), // let go just after the last note
            (MidiControlKind::PitchBend, 1_680, 4_000),
        ] {
            p.add_control_point(t, c, kind, tick, value).unwrap();
        }
        let before = p.clone();
        assert_eq!(p.scale_notes_time(t, c, &[], 2, 1), 3);
        assert_eq!(
            points(&p, t, c, SUSTAIN),
            [(0, 127), (2_400, 0), (2_520, 127), (5_400, 0)]
        );
        assert_eq!(
            points(&p, t, c, MidiControlKind::PitchBend),
            [(2_880, 4_000)]
        );
        assert_eq!(p.scale_notes_time(t, c, &[], 1, 2), 3);
        assert_eq!(p.clip(t, c), before.clip(t, c), "there and back");
    }

    #[test]
    fn half_speed_keeps_a_late_pedal_release_inside_the_clip() {
        let (mut p, t, c) = clip();
        p.add_note(t, c, 60, 100, 0, 960).unwrap();
        p.add_control_point(t, c, SUSTAIN, 0, 127).unwrap();
        p.add_control_point(t, c, SUSTAIN, 5_000, 0).unwrap();
        p.scale_notes_time(t, c, &[], 2, 1);
        let clip = p.clip(t, c).unwrap();
        assert_eq!(points(&p, t, c, SUSTAIN), [(0, 127), (10_000, 0)]);
        assert!(clip.length_ticks > 10_000, "the release still plays");
        assert_eq!(p.compile_sequence().control_events.len(), 2);
    }

    #[test]
    fn some_notes_leave_the_pedal_and_take_their_own_key_pressure() {
        let (mut p, t, c) = clip();
        let low = p.add_note(t, c, 48, 100, 0, 1_920).unwrap();
        p.add_note(t, c, 60, 100, 0, 1_920).unwrap();
        for (kind, tick) in [
            (SUSTAIN, 480),
            (MidiControlKind::PolyPressure(48), 480),
            (MidiControlKind::PolyPressure(60), 480),
        ] {
            p.add_control_point(t, c, kind, tick, 90).unwrap();
        }
        assert_eq!(p.scale_notes_time(t, c, &[low], 1, 2), 1);
        assert_eq!(points(&p, t, c, SUSTAIN), [(480, 90)]);
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(48)),
            [(240, 90)]
        );
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(60)),
            [(480, 90)]
        );
        // Reversed inside its note (0..960): silent pressure, then 90.
        assert_eq!(p.reverse_notes(t, c, &[low]), 1);
        assert_eq!(
            points(&p, t, c, MidiControlKind::PolyPressure(48)),
            [(0, 90), (720, 0)]
        );
        assert_eq!(points(&p, t, c, SUSTAIN), [(480, 90)]);
    }

    #[test]
    fn reverse_plays_every_controller_backwards_with_the_notes() {
        let (mut p, t, c) = clip();
        for start in [480, 960, 1_440, 1_920] {
            p.add_note(t, c, 60, 100, start, 480).unwrap();
        }
        let (from, to) = (480, 2_400);
        let bend = MidiControlKind::PitchBend;
        let volume = MidiControlKind::ControlChange(7);
        for (kind, tick, value) in [
            (SUSTAIN, 960, 127),
            (SUSTAIN, 1_440, 0),
            (bend, 480, 0),
            (bend, 1_920, 1_000),
            (bend, 2_160, 2_000),
            (volume, 1_440, 80),
            (volume, 1_920, 100),
            (MidiControlKind::ProgramChange, 960, 5),
            (SUSTAIN, 3_000, 10), // after the notes: stays
        ] {
            p.add_control_point(t, c, kind, tick, value).unwrap();
        }
        let old = p.clone();
        assert_eq!(p.reverse_notes(t, c, &[]), 4);
        for (kind, before) in [(SUSTAIN, 0), (bend, 0), (volume, 80)] {
            let (was, now) = (points(&old, t, c, kind), points(&p, t, c, kind));
            for tick in from..to {
                assert_eq!(
                    value_at(&now, tick, before),
                    value_at(&was, to - 1 - (tick - from), before),
                    "{kind:?} at {tick}"
                );
            }
        }
        assert_eq!(
            points(&p, t, c, SUSTAIN),
            [(1_440, 127), (1_920, 0), (3_000, 10)],
            "no needless points"
        );
        assert_eq!(points(&p, t, c, MidiControlKind::ProgramChange), [(960, 5)]);
        let mut ids: Vec<u64> = p
            .clip(t, c)
            .unwrap()
            .control_events
            .iter()
            .map(|p| p.id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), p.clip(t, c).unwrap().control_events.len());
    }

    #[test]
    fn reversing_a_pedalled_phrase_never_leaves_the_pedal_down() {
        let (mut p, t, c) = clip();
        p.add_note(t, c, 60, 100, 0, 960).unwrap();
        p.add_note(t, c, 64, 100, 960, 960).unwrap();
        p.add_control_point(t, c, SUSTAIN, 0, 127).unwrap();
        p.add_control_point(t, c, SUSTAIN, 960, 0).unwrap();
        p.reverse_notes(t, c, &[]);
        assert_eq!(points(&p, t, c, SUSTAIN), [(0, 0), (960, 127), (1_920, 0)]);
    }
}
