//! Copy / cut / paste / duplicate / select-all shortcuts shared by the Arrangement and
//! Piano Roll.
//!
//! Copied items go to the system clipboard as tagged JSON (so Ctrl+V works across
//! OverDAW windows) and to an in-app slot so menu "Paste" works without reading the
//! OS clipboard (egui only delivers clipboard text through a Ctrl+V `Paste` event).

use daw_core::{
    AudioClip, AutomationLane, Clip, MAX_LOOP_ITERATIONS_PER_CLIP, MidiNote, Project, Track,
};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::SelectedClip;

const HEADER: &str = "OverDAW clipboard v2\n";
/// Bound external text before cloning or parsing it. In-app copies do not
/// need to make a round trip through JSON.
const MAX_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024;

/// A clip's content inside a copied arrangement selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum CopiedClipData {
    Midi(Clip),
    Audio(AudioClip),
}

/// One clip of a copied arrangement selection, positioned relative to the selection's
/// top track and earliest start so the group keeps its shape when pasted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CopiedClip {
    pub track_offset: usize,
    pub start_offset: u64,
    pub data: CopiedClipData,
    // Optional so a v2 clipboard from an earlier OverDAW still pastes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    automation: Vec<CopiedLane>,
    /// The linked phrase the clip was copied from; a paste goes back into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phrase: Option<u64>,
}

/// Use the plug-in identity, not just its slot: a different insert can use
/// the same parameter ID. Never create routes or plug-ins from clipboard data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum CopiedTarget {
    Volume,
    Pan,
    Send {
        return_id: u64,
    },
    Plugin {
        slot: u8,
        param_id: u32,
        plugin_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CopiedLane {
    target: CopiedTarget,
    // Points are relative to their clip, not the whole selection.
    lane: AutomationLane,
}

impl CopiedTarget {
    fn destination<'a>(&self, track: &'a mut Track) -> Option<&'a mut AutomationLane> {
        match self {
            Self::Volume => Some(&mut track.volume_automation),
            Self::Pan => Some(&mut track.pan_automation),
            Self::Send { return_id } => track
                .send_automation
                .iter_mut()
                .find(|send| send.return_id == *return_id)
                .map(|send| &mut send.lane),
            Self::Plugin {
                slot,
                param_id,
                plugin_id,
            } => {
                if track.plugin_id_at_slot(*slot) != plugin_id.as_deref() {
                    return None;
                }
                let index = track.param_lane_index(*slot, *param_id)?;
                Some(&mut track.param_automation[index].lane)
            }
        }
    }
}

impl CopiedClip {
    // Menu Paste and Duplicate can arrive as typed data without passing
    // through JSON. Apply the same row and loop limits at both boundaries.
    fn bound_shape(&mut self) -> Option<()> {
        if self.track_offset >= daw_core::MAX_TRACKS {
            return None;
        }
        let (looped, cycle, length) = match &mut self.data {
            CopiedClipData::Midi(clip) => {
                (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
            }
            CopiedClipData::Audio(clip) => {
                (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
            }
        };
        *length = (*length).max(1);
        if looped {
            *length = (*length).min(cycle.saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP));
        }
        for copied_lane in &mut self.automation {
            copied_lane.lane.points.retain(|p| p.tick < *length);
            copied_lane.lane.sanitize(match copied_lane.target {
                CopiedTarget::Volume => 0.0..=1.5,
                CopiedTarget::Pan => -1.0..=1.0,
                _ => 0.0..=1.0,
            });
        }
        Some(())
    }

    /// Whether the clip was linked when it was copied.
    pub(crate) fn was_linked(&self) -> bool {
        self.phrase.is_some()
    }

    pub(crate) fn has_automation(&self) -> bool {
        !self.automation.is_empty()
    }

    fn capture_automation(&mut self, track: &Track, start: u64, len: u64, repeat: bool) {
        let span = start..start.saturating_add(len);
        let mut collect = |target, lane: &AutomationLane| {
            // A repeated passage needs its actual edge values even when
            // the first or last breakpoint is far outside the clip. Keep
            // flat lanes sparse and leave Cut's explicit points alone.
            let mut anchored;
            let lane = if repeat && lane.points.windows(2).any(|p| p[0].value != p[1].value) {
                anchored = lane.clone();
                anchored.anchor_at(&[start, span.end.saturating_sub(1)]);
                &anchored
            } else {
                lane
            };
            let points: Vec<_> = lane
                .points
                .iter()
                .copied()
                .filter(|p| span.contains(&p.tick))
                .map(|mut p| {
                    p.tick -= start;
                    p
                })
                .collect();
            if !points.is_empty() {
                self.automation.push(CopiedLane {
                    target,
                    lane: AutomationLane {
                        enabled: lane.enabled,
                        points,
                    },
                });
            }
        };
        collect(CopiedTarget::Volume, &track.volume_automation);
        collect(CopiedTarget::Pan, &track.pan_automation);
        for send in &track.send_automation {
            collect(
                CopiedTarget::Send {
                    return_id: send.return_id,
                },
                &send.lane,
            );
        }
        for param in &track.param_automation {
            collect(
                CopiedTarget::Plugin {
                    slot: param.slot,
                    param_id: param.param_id,
                    plugin_id: track.plugin_id_at_slot(param.slot).map(str::to_owned),
                },
                &param.lane,
            );
        }
    }
}

/// Something that can be pasted back into a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum ClipboardItem {
    /// Notes with `start_tick` relative to the earliest copied note.
    Notes(Vec<MidiNote>),
    /// One or more arrangement clips.
    Clips(Vec<CopiedClip>),
}

/// A clip in the arrangement selection: `(track_id, clip)`.
pub(crate) type ClipRef = (u64, SelectedClip);

impl ClipboardItem {
    fn encode(&self) -> String {
        format!(
            "{HEADER}{}",
            serde_json::to_string(self).unwrap_or_default()
        )
    }

    fn decode(text: &str) -> Option<Self> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return None;
        }
        let body = text.strip_prefix(HEADER)?;
        let mut item: Self = serde_json::from_str(body).ok()?;
        // Foreign clipboard JSON (or a NaN that serialized as 1e999) must
        // not smuggle non-finite floats into pasted audio clips, and a
        // looped clip's length must respect the playback iteration cap
        // (an uncapped length/cycle would freeze the timeline painters).
        if let Self::Clips(clips) = &mut item {
            for copied in clips {
                copied.bound_shape()?;
                if let CopiedClipData::Audio(clip) = &mut copied.data {
                    if !clip.offset_secs.is_finite() {
                        clip.offset_secs = 0.0;
                    }
                    if !clip.gain.is_finite() {
                        clip.gain = 1.0;
                    }
                    clip.pitch_semitones = clip.pitch_semitones.clamp(-24, 24);
                    clip.detune_cents = if clip.detune_cents.is_finite() {
                        clip.detune_cents.clamp(-100.0, 100.0)
                    } else {
                        0.0
                    };
                    if clip
                        .source_window_secs
                        .is_some_and(|secs| !secs.is_finite())
                    {
                        clip.source_window_secs = None;
                    }
                    for marker in &mut clip.warp_markers {
                        if !marker.source_secs.is_finite() {
                            marker.source_secs = clip.offset_secs;
                        }
                    }
                    for take in &mut clip.takes {
                        if !take.offset_secs.is_finite() {
                            take.offset_secs = 0.0;
                        }
                    }
                }
            }
        }
        Some(item)
    }

    /// Copies arrangement clips (MIDI notes included), keeping their relative layout.
    pub(crate) fn from_clips(project: &Project, clips: &[ClipRef]) -> Option<Self> {
        let tempo = project.tempo_map();
        let mut entries = Vec::with_capacity(clips.len());
        for &(track, clip) in clips {
            let index = project.tracks.iter().position(|t| t.id == track)?;
            let (start, data) = match clip {
                SelectedClip::Midi(id) => {
                    let c = project.clip(track, id)?;
                    (c.start_tick, CopiedClipData::Midi(c.clone()))
                }
                SelectedClip::Audio(id) => {
                    let mut c = project.audio_clip(track, id)?.clone();
                    if c.source_window_secs.is_none() {
                        c.source_window_secs = Some(c.source_duration_secs(&tempo));
                    }
                    (c.start_tick, CopiedClipData::Audio(c))
                }
            };
            let phrase = match clip {
                SelectedClip::Midi(id) => project.phrase_of(id),
                SelectedClip::Audio(_) => None,
            };
            entries.push((index, start, data, phrase));
        }
        let top = entries.iter().map(|e| e.0).min()?;
        let first = entries.iter().map(|e| e.1).min()?;
        Some(Self::Clips(
            entries
                .into_iter()
                .map(|(index, start, data, phrase)| CopiedClip {
                    track_offset: index - top,
                    start_offset: start - first,
                    data,
                    automation: Vec::new(),
                    phrase,
                })
                .collect(),
        ))
    }

    /// Capture the same half-open spans that Delete will remove, before
    /// changing the project. Duplicate uses its own in-project transfer.
    pub(crate) fn for_cut(project: &Project, clips: &[ClipRef]) -> Option<Self> {
        Self::with_automation(project, clips, false)
    }

    fn with_automation(project: &Project, clips: &[ClipRef], repeat: bool) -> Option<Self> {
        let mut item = Self::from_clips(project, clips)?;
        if let Self::Clips(entries) = &mut item {
            for (entry, &(track, clip)) in entries.iter_mut().zip(clips) {
                let (start, len) = clip.bounds(project, track)?;
                entry.capture_automation(project.track(track)?, start, len, repeat);
            }
        }
        Some(item)
    }

    /// Copies `ids` from a MIDI clip, rebased so the earliest note starts at tick 0.
    pub(crate) fn from_notes(
        project: &Project,
        track: u64,
        clip: u64,
        ids: &[u64],
    ) -> Option<Self> {
        let mut notes: Vec<MidiNote> = project
            .clip(track, clip)?
            .notes
            .iter()
            .filter(|note| ids.contains(&note.id))
            .copied()
            .collect();
        let first = notes.iter().map(|note| note.start_tick).min()?;
        for note in &mut notes {
            note.start_tick -= first;
        }
        notes.sort_by_key(|note| (note.start_tick, note.pitch));
        Some(Self::Notes(notes))
    }
}

fn memory_id() -> egui::Id {
    egui::Id::NULL.with("overdaw in-app clipboard")
}

/// Puts `item` on the system clipboard and in the in-app slot.
pub(crate) fn store(ctx: &egui::Context, item: ClipboardItem) {
    ctx.copy_text(item.encode());
    ctx.data_mut(|data| data.insert_temp(memory_id(), std::sync::Arc::new(item)));
}

/// Menu and palette predicates inspect a shared item without copying the clip data.
pub(crate) fn shared_item(ctx: &egui::Context) -> Option<std::sync::Arc<ClipboardItem>> {
    ctx.data(|data| data.get_temp(memory_id()))
}

/// Clone only when dispatching Paste.
pub(crate) fn in_app(ctx: &egui::Context) -> Option<ClipboardItem> {
    shared_item(ctx).as_deref().cloned()
}

/// Editing shortcuts pressed this frame. Read only when the pane owns the keyboard.
#[derive(Debug, Default)]
pub(crate) struct EditShortcuts {
    pub copy: bool,
    pub cut: bool,
    pub paste: Option<ClipboardItem>,
    pub duplicate: bool,
    pub select_all: bool,
    /// Ctrl+L: loop playback over the selection.
    pub loop_selection: bool,
    /// Ctrl+E: split at the playhead.
    pub split: bool,
}

pub(crate) fn edit_shortcuts(ui: &egui::Ui) -> EditShortcuts {
    let mut out = EditShortcuts::default();
    let mut paste_text = None;
    let map = crate::shortcuts::Keymap::get(ui.ctx());
    ui.input(|input| {
        for event in &input.events {
            match event {
                egui::Event::Copy => out.copy = true,
                egui::Event::Cut => out.cut = true,
                egui::Event::Paste(text) => {
                    // Large in-app cuts can still be pasted from the menu.
                    paste_text = (text.len() <= MAX_CLIPBOARD_BYTES).then(|| text.clone());
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } => {
                    use crate::CommandId as Id;
                    out.duplicate |= map.matches(Id::Duplicate, *key, *modifiers);
                    out.select_all |= map.matches(Id::SelectAll, *key, *modifiers);
                    out.loop_selection |= map.matches(Id::LoopSelection, *key, *modifiers);
                    out.split |= map.matches(Id::Split, *key, *modifiers);
                }
                _ => {}
            }
        }
    });
    // Text copied in another app means the clipboard no longer holds an OverDAW item:
    // ignore the paste and forget the in-app copy so menus agree with Ctrl+V.
    if let Some(text) = paste_text {
        out.paste = ClipboardItem::decode(&text);
        if out.paste.is_none() {
            ui.ctx()
                .data_mut(|data| data.remove::<std::sync::Arc<ClipboardItem>>(memory_id()));
        }
    }
    out
}

/// Pastes copied clips with their top track on `track` and earliest start at `tick`,
/// giving every clip and note fresh ids. Ordinary copies can stack on the last track,
/// but automated cuts need a distinct destination for each source row.
pub(crate) fn paste_clips(
    project: &mut Project,
    track: u64,
    tick: u64,
    clips: &[CopiedClip],
) -> Result<Vec<ClipRef>, &'static str> {
    let Some(top) = project.tracks.iter().position(|t| t.id == track) else {
        return Err("Select a track before pasting clips");
    };
    if project.tracks[top].is_frozen() {
        return Err("Unfreeze the track before pasting clips");
    }
    place_clips(project, top, tick, clips, false)
}

/// Paste an internal range snapshot on exactly the original tracks;
/// never clamp or reroute rows when duplicating an arrangement range.
pub(crate) fn paste_clips_exact(
    project: &mut Project,
    track: u64,
    tick: u64,
    clips: &[CopiedClip],
) -> Result<Vec<ClipRef>, &'static str> {
    let top = project
        .tracks
        .iter()
        .position(|t| t.id == track)
        .ok_or("Select the range again")?;
    place_clips(project, top, tick, clips, true)
}

/// Capture every source before inserting any copies. This also handles a drag
/// onto another source row without rereading automation we just wrote. Never
/// publish the snapshot to either clipboard.
pub(crate) fn drag_copy_clips(
    project: &mut Project,
    group: &[ClipRef],
    first_tick: u64,
    track_delta: i64,
    follow_automation: bool,
) -> Result<Vec<ClipRef>, &'static str> {
    let top = group
        .iter()
        .filter_map(|(id, _)| project.tracks.iter().position(|t| t.id == *id))
        .min()
        .and_then(|i| usize::try_from(i as i64 + track_delta).ok())
        .ok_or("Choose a destination that fits every selected clip")?;
    let item = if follow_automation {
        ClipboardItem::for_cut(project, group)
    } else {
        ClipboardItem::from_clips(project, group)
    };
    let Some(ClipboardItem::Clips(copied)) = item else {
        return Err("Select clips to copy");
    };
    place_clips(project, top, first_tick, &copied, true)
}

pub(crate) const MAX_NEW_CLIPS: u64 = 1024;
pub(crate) const MAX_REPEATS: u64 = 64;
pub(crate) const REPEAT_TEMPO_MISMATCH: &str =
    "Audio changes length here · enable Follow Project Tempo to repeat";

/// Build all repeats from one immutable snapshot. The caller uses a throwaway
/// project until the entire batch succeeds; one late failure rolls it all back.
pub(crate) fn repeat_clips(
    trial: &mut Project,
    group: &[ClipRef],
    first: u64,
    stride: u64,
    count: u64,
    follow: bool,
) -> Result<Vec<ClipRef>, &'static str> {
    let item = if follow {
        ClipboardItem::with_automation(trial, group, true)
    } else {
        ClipboardItem::from_clips(trial, group)
    };
    let Some(ClipboardItem::Clips(snapshot)) = item else {
        return Err("Select clips to repeat");
    };
    let top = group
        .iter()
        .filter_map(|(id, _)| trial.tracks.iter().position(|t| t.id == *id))
        .min()
        .ok_or("Select clips to repeat")?;
    // Event budgets alone don't bound a large stack of alternate takes or
    // automation. Bound the *whole* growth before allocating repeated copies.
    let bytes = serde_json::to_vec(&snapshot)
        .map_err(|_| "Could not measure the phrase")?
        .len();
    if bytes.saturating_mul(count as usize) > MAX_CLIPBOARD_BYTES {
        return Err("Phrase too large to repeat this many times");
    }
    // Guard both sides of the entire run before placing any copies.
    // The incoming first point would otherwise tilt the original's tail.
    // Only the right side needs curve subdivision, which must stay outside
    // the destination so it cannot collide with the generated copies.
    let until = first + count * stride;
    for entry in &snapshot {
        let row = &mut trial.tracks[top + entry.track_offset];
        for copied in &entry.automation {
            let lane = copied
                .target
                .destination(row)
                .ok_or("Missing automation lane")?;
            if lane.points.windows(2).any(|p| p[0].value != p[1].value) {
                lane.anchor_at(&[until]);
                if let Some(edge) = first.checked_sub(1)
                    && let Some(held) = lane.value_at(edge)
                {
                    lane.insert_point(edge, held);
                }
            }
        }
    }
    let mut last = Vec::new();
    for i in 0..count {
        let tick = first + i * stride;
        last = place_clips(trial, top, tick, &snapshot, true)?;
        for (&(row, clip), &(_, original)) in last.iter().zip(group) {
            let src = original.bounds(trial, row);
            let dst = clip.bounds(trial, row);
            if src.map(|(_, len)| len) != dst.map(|(_, len)| len) {
                return Err(REPEAT_TEMPO_MISMATCH);
            }
        }
    }
    Ok(last)
}

fn place_clips(
    project: &mut Project,
    top: usize,
    tick: u64,
    clips: &[CopiedClip],
    exact_drop: bool,
) -> Result<Vec<ClipRef>, &'static str> {
    let last = project.tracks.len() - 1;
    // Validate the whole selection first: a single incompatible send or
    // parameter must not produce a partial paste or silently lose points.
    let mut plan = Vec::with_capacity(clips.len());
    let preserve_rows = clips.iter().any(CopiedClip::has_automation);
    let mut source_rows = std::collections::HashMap::new();
    let tempo = project.tempo_map();
    for source in clips {
        let mut entry = source.clone();
        entry
            .bound_shape()
            .ok_or("Invalid source track in pasted clips")?;
        let wanted = top
            .checked_add(entry.track_offset)
            .ok_or("Invalid source track in pasted clips")?;
        let index = if exact_drop {
            // A drag must never land on a different row than its preview.
            if !project
                .tracks
                .get(wanted)
                .is_some_and(|t| t.accepts_clips())
            {
                return Err("Choose a destination that fits every selected clip");
            }
            wanted
        } else {
            let wanted = wanted.min(last);
            (0..=last)
                .filter(|&i| project.tracks[i].accepts_clips())
                .min_by_key(|&i| (i.abs_diff(wanted), i < wanted))
                .ok_or("No track accepts clips")?
        };
        // Last-row clamping or skipping a frozen/return track can fold two
        // rows together. Their same-tick lane points would then overwrite.
        if preserve_rows
            && source_rows
                .insert(index, entry.track_offset)
                .is_some_and(|prior| prior != entry.track_offset)
        {
            return Err(
                "Paste needs separate tracks for automation. Select a higher track or undo Cut.",
            );
        }
        let timing_error = "Pasted clips would extend past the end of the timeline";
        let start = tick.checked_add(entry.start_offset).ok_or(timing_error)?;
        let length = match &mut entry.data {
            CopiedClipData::Midi(clip) => {
                clip.sanitize_for_paste();
                clip.start_tick = start;
                clip.length_ticks
            }
            CopiedClipData::Audio(clip) => {
                clip.sanitize_for_paste(&tempo);
                clip.retime(&tempo, &tempo, start);
                clip.length_ticks
            }
        };
        start.checked_add(length).ok_or(timing_error)?;
        for copied in &entry.automation {
            if copied
                .lane
                .points
                .iter()
                .any(|p| start.checked_add(p.tick).is_none())
            {
                return Err(timing_error);
            }
            let Some(lane) = copied.target.destination(&mut project.tracks[index]) else {
                return Err(if exact_drop {
                    "Copy needs matching send and plug-in lanes. Try the original track."
                } else {
                    "Paste needs matching send and plug-in lanes. Paste on the original track or undo Cut."
                });
            };
            // In particular, don't overwrite a source point when a copy
            // partially overlaps its original. Reject the whole drag instead.
            if exact_drop
                && copied.lane.points.iter().any(|point| {
                    lane.points
                        .binary_search_by_key(&start.saturating_add(point.tick), |p| p.tick)
                        .is_ok()
                })
            {
                return Err(
                    "Copy would overwrite automation. Choose another position or turn off automation follow.",
                );
            }
        }
        plan.push((entry, index, start));
    }
    // Validate the final, tempo-adjusted bounds before allocating IDs or
    // inserting automation. Every linked copy must have exactly one new
    // partner per group row, with no existing recording at those bounds.
    if exact_drop {
        let mut linked = std::collections::HashSet::new();
        let conflict = "Copy needs a clear, aligned position for every linked recording.";
        for (entry, index, start) in &plan {
            let row = &project.tracks[*index];
            if let CopiedClipData::Audio(clip) = &entry.data
                && row.edit_group != 0
                && (!linked.insert((*index, *start, clip.length_ticks))
                    || row
                        .audio_clips
                        .iter()
                        .any(|c| (c.start_tick, c.length_ticks) == (*start, clip.length_ticks)))
            {
                return Err(conflict);
            }
        }
        for &(index, start, length) in &linked {
            let group = project.tracks[index].edit_group;
            if project
                .tracks
                .iter()
                .enumerate()
                .any(|(i, row)| row.edit_group == group && !linked.contains(&(i, start, length)))
            {
                return Err(conflict);
            }
        }
    }
    let mut pasted = Vec::with_capacity(clips.len());
    for (entry, index, start) in plan {
        for copied in &entry.automation {
            let lane = copied
                .target
                .destination(&mut project.tracks[index])
                .expect("paste preflight validated the destination lane");
            lane.enabled |= copied.lane.enabled;
            for point in &copied.lane.points {
                let i = lane.insert_point(start.saturating_add(point.tick), point.value);
                lane.points[i].curve = point.curve;
            }
        }
        let selected = match entry.data {
            CopiedClipData::Midi(mut clip) => {
                clip.id = project.allocate_id();
                clip.reassign_note_ids(|| project.allocate_id());
                let selected = SelectedClip::Midi(clip.id);
                project.tracks[index].clips.push(clip);
                if let (Some(phrase), SelectedClip::Midi(id)) = (entry.phrase, selected) {
                    project.rejoin_phrase(phrase, id);
                }
                selected
            }
            CopiedClipData::Audio(mut clip) => {
                clip.id = project.allocate_id();
                let selected = SelectedClip::Audio(clip.id);
                project.tracks[index].audio_clips.push(clip);
                selected
            }
        };
        pasted.push((project.tracks[index].id, selected));
    }
    Ok(pasted)
}

/// Earliest start and latest end of a set of clips.
pub(crate) fn group_span(project: &Project, clips: &[ClipRef]) -> Option<(u64, u64)> {
    clips
        .iter()
        .filter_map(|&(track, clip)| clip.bounds(project, track))
        .fold(None, |span, (start, length)| {
            let end = start.saturating_add(length);
            Some(span.map_or((start, end), |(lo, hi): (u64, u64)| {
                (lo.min(start), hi.max(end))
            }))
        })
}

/// Duplicates a group of clips right after itself (same tracks, shifted by its span).
/// With `follow_automation`, the copied clips' spans also duplicate their
/// automation points at the same shift.
pub(crate) fn duplicate_clips(
    project: &mut Project,
    clips: &[ClipRef],
    follow_automation: bool,
) -> Result<Vec<ClipRef>, &'static str> {
    let (Some((group_start, end)), Some(ClipboardItem::Clips(copied))) = (
        group_span(project, clips),
        ClipboardItem::from_clips(project, clips),
    ) else {
        return Err("Select a clip to duplicate.");
    };
    let spans: Vec<(u64, u64, u64)> = clips
        .iter()
        .filter_map(|&(track, clip)| {
            clip.bounds(project, track)
                .map(|(start, len)| (track, start, len))
        })
        .collect();
    let top = clips
        .iter()
        .filter_map(|&(track, _)| project.tracks.iter().position(|t| t.id == track))
        .min()
        .map(|index| project.tracks[index].id);
    let Some(track) = top else {
        return Err("Select a clip to duplicate.");
    };
    let delta =
        i64::try_from(end - group_start).map_err(|_| "Clip timing is too large to duplicate.")?;
    if follow_automation
        && spans.iter().any(|&(t, start, len)| {
            project.copied_automation_conflicts(t, start, start.saturating_add(len), delta)
        })
    {
        return Err(
            "Duplicate would overwrite automation. Choose another position or turn off Automation Follow.",
        );
    }
    let pasted = paste_clips_exact(project, track, end, &copied)?;
    if follow_automation {
        for (track, start, len) in spans {
            project.duplicate_automation_in_span(
                track,
                track,
                start,
                start.saturating_add(len),
                delta,
            );
        }
    }
    Ok(pasted)
}

/// Deletes every clip in `clips`. Returns how many were removed. With
/// `follow_automation`, automation inside each clip's span is removed too.
pub(crate) fn delete_clips(
    project: &mut Project,
    clips: &[ClipRef],
    follow_automation: bool,
) -> usize {
    let spans: Vec<(u64, u64, u64)> = clips
        .iter()
        .filter_map(|&(track, clip)| {
            clip.bounds(project, track)
                .map(|(start, len)| (track, start, len))
        })
        .collect();
    let removed = clips
        .iter()
        .filter(|&&(track, clip)| match clip {
            SelectedClip::Midi(id) => project.delete_clip(track, id),
            SelectedClip::Audio(id) => project.delete_audio_clip(track, id),
        })
        .count();
    if follow_automation {
        for (track, start, len) in spans {
            project.remove_automation_in_span(track, start, start.saturating_add(len));
        }
    }
    removed
}

/// Moves a group by `ticks` and `tracks`, keeping its shape. Returns the clips' new
/// `(track, clip)` refs, or `None` if the move would leave the track list or land on a
/// return track. Moves that
/// would start before tick 0 are clamped so the earliest clip lands on 0.
pub(crate) fn move_clips(
    project: &mut Project,
    clips: &[ClipRef],
    ticks: i64,
    tracks: i64,
    follow_automation: bool,
) -> Option<Vec<ClipRef>> {
    let (earliest, _) = group_span(project, clips)?;
    let ticks = ticks.max(-(earliest as i64));
    let mut plan = Vec::with_capacity(clips.len());
    for &(track, clip) in clips {
        let index = project.tracks.iter().position(|t| t.id == track)? as i64 + tracks;
        let target = project
            .tracks
            .get(usize::try_from(index).ok()?)
            .filter(|t| t.accepts_clips())?
            .id;
        let (start, len) = clip.bounds(project, track)?;
        plan.push((
            track,
            clip,
            target,
            (start as i64 + ticks) as u64,
            start,
            len,
        ));
    }
    for &(track, clip, target, start, _, _) in &plan {
        clip.move_to(project, track, target, start);
    }
    if follow_automation {
        // Batch extraction: every source span is taken before any point is
        // inserted, so one clip's moved points cannot be shifted again by
        // a later clip's span.
        let moves: Vec<(u64, u64, u64, u64, i64)> = plan
            .iter()
            .map(|&(track, _, target, start, old_start, len)| {
                (
                    track,
                    target,
                    old_start,
                    old_start + len,
                    start as i64 - old_start as i64,
                )
            })
            .collect();
        project.carry_automation_batch(&moves);
    }
    Some(
        plan.into_iter()
            .map(|(_, clip, target, _, _, _)| (target, clip))
            .collect(),
    )
}

/// "Copied clip “Verse”" for one clip, "Copied 3 clips" for several.
pub(crate) fn clips_label(project: &Project, clips: &[ClipRef]) -> String {
    match clips {
        [(track, clip)] => {
            let name = match *clip {
                SelectedClip::Midi(id) => project.clip(*track, id).map(|c| c.name.clone()),
                SelectedClip::Audio(id) => project.audio_clip(*track, id).map(|c| c.name.clone()),
            };
            name.map_or_else(|| "1 clip".to_owned(), |name| format!("clip “{name}”"))
        }
        _ => count_label(clips.len(), "clip"),
    }
}

/// How many of `clips` play a linked phrase.
pub(crate) fn linked_count(project: &Project, clips: &[ClipRef]) -> usize {
    clips
        .iter()
        .filter(|(_, clip)| {
            matches!(clip, SelectedClip::Midi(id) if !project.linked_copies(*id).is_empty())
        })
        .count()
}

/// [`clips_label`] for copies just made, saying which ones follow a phrase.
pub(crate) fn copies_label(project: &Project, copies: &[ClipRef]) -> String {
    let label = clips_label(project, copies);
    match linked_count(project, copies) {
        0 => label,
        n if n == copies.len() => format!("{label} · linked, so edits reach every copy"),
        n => format!("{label} · {n} linked, so edits reach every copy"),
    }
}

/// Sorts the selected MIDI clips into sets that play the same notes: per
/// track, or across tracks when that is all the selection holds. Only sets
/// that are not one phrase already are worth linking.
pub(crate) fn linkable_sets(
    project: &Project,
    clips: &[ClipRef],
) -> Result<Vec<Vec<u64>>, &'static str> {
    let midi: Vec<(u64, &Clip)> = clips
        .iter()
        .filter_map(|&(track, clip)| match clip {
            SelectedClip::Midi(id) => project.clip(track, id).map(|c| (track, c)),
            SelectedClip::Audio(_) => None,
        })
        .collect();
    if midi.len() < 2 {
        return Err("Select two or more MIDI clips to link");
    }
    let sets = |same_track: bool| {
        let mut sets: Vec<Vec<(u64, &Clip)>> = Vec::new();
        for &(track, clip) in &midi {
            match sets
                .iter_mut()
                .find(|set| (!same_track || set[0].0 == track) && set[0].1.same_phrase(clip))
            {
                Some(set) => set.push((track, clip)),
                None => sets.push(vec![(track, clip)]),
            }
        }
        sets.retain(|set| set.len() > 1);
        sets
    };
    let mut found = sets(true);
    if found.is_empty() {
        found = sets(false);
    }
    if found.is_empty() {
        return Err(
            "These clips play different notes. Use Duplicate Linked to make a copy that follows",
        );
    }
    let found: Vec<Vec<u64>> = found
        .into_iter()
        .map(|set| set.into_iter().map(|(_, c)| c.id).collect::<Vec<_>>())
        .filter(|set| {
            let linked = project.linked_copies(set[0]);
            !set.iter().all(|id| linked.contains(id))
        })
        .collect();
    if found.is_empty() {
        return Err("These clips are linked already");
    }
    Ok(found)
}

/// Result of [`paste_notes`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PastedNotes {
    pub ids: Vec<u64>,
    /// New clip length when the clip had to grow to fit the notes.
    pub extended_to: Option<u64>,
}

/// Pastes notes into a MIDI clip at clip-local `tick`, giving them fresh ids. If any
/// note would end past the clip, the clip grows to the next bar line so nothing is lost.
pub(crate) fn paste_notes(
    project: &mut Project,
    track: u64,
    clip: u64,
    tick: u64,
    notes: &[MidiNote],
) -> PastedNotes {
    let Some((origin, length)) = project
        .clip(track, clip)
        .map(|c| (c.start_tick, c.length_ticks))
    else {
        return PastedNotes::default();
    };
    // Reject an unplaceable phrase as a unit, before resizing the clip
    // or allocating note IDs. Rounding a *valid* end to a bar may saturate.
    let Some(end) = notes.iter().try_fold(0_u64, |max_end, note| {
        let end = tick
            .checked_add(note.start_tick)?
            .checked_add(note.duration_ticks.max(1))?;
        origin.checked_add(end)?;
        Some(max_end.max(end))
    }) else {
        return PastedNotes::default();
    };
    let mut extended_to = None;
    if end > length {
        let last = origin.saturating_add(end.saturating_sub(1));
        let new_length = project
            .signature_map()
            .next(last, daw_core::GridDivision::Bar)
            .saturating_sub(origin);
        if project.resize_clip(track, clip, new_length) {
            extended_to = Some(new_length);
        }
    }
    let ids = notes
        .iter()
        .filter_map(|note| {
            let start = tick.checked_add(note.start_tick)?;
            project.add_note_with_channel(
                track,
                clip,
                note.pitch,
                note.velocity,
                start,
                note.duration_ticks,
                note.channel,
            )
        })
        .collect();
    PastedNotes { ids, extended_to }
}

/// "1 note" / "4 notes".
pub(crate) fn count_label(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Text an egui frame put on the system clipboard (test helper).
#[cfg(test)]
pub(crate) fn copied_text(output: &egui::FullOutput) -> Option<String> {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_a_looped_clip_stamps_one_cycle_not_the_arranged_span() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 4 * 960)
            .unwrap();
        let tempo = project.tempo_map();
        let expected = {
            let clip = project.audio_clip_mut(track, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.source_window_secs = None;
            clip.source_duration_secs(&tempo)
        };
        let item = ClipboardItem::from_clips(&project, &[(track, SelectedClip::Audio(clip_id))])
            .expect("audio clip copies");
        let ClipboardItem::Clips(entries) = item else {
            panic!("expected arrangement clips");
        };
        let CopiedClipData::Audio(copied) = &entries[0].data else {
            panic!("expected an audio clip");
        };
        assert_eq!(
            copied.source_window_secs,
            Some(expected),
            "looped copy must store one cycle, not the four-cycle span"
        );
    }

    #[test]
    fn decode_clamps_looped_clip_lengths_to_the_iteration_cap() {
        // Foreign clipboard JSON can carry a looped clip whose length is
        // astronomically past the playback iteration cap; pasting it must
        // not hand the timeline painters an effectively unbounded loop.
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let audio_id = project
            .add_audio_clip(track, "Loop", "loop.wav", 0, 960)
            .unwrap();
        {
            let clip = project.audio_clip_mut(track, audio_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
            clip.length_ticks = u64::MAX;
        }
        let midi_id = project.add_clip(track, "Loop", 0, 960).unwrap();
        {
            let clip = project.clip_mut(track, midi_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(480);
            clip.length_ticks = u64::MAX;
        }
        let item = ClipboardItem::from_clips(
            &project,
            &[
                (track, SelectedClip::Audio(audio_id)),
                (track, SelectedClip::Midi(midi_id)),
            ],
        )
        .expect("clips copy");
        let decoded = ClipboardItem::decode(&item.encode()).expect("decodes");
        let ClipboardItem::Clips(entries) = decoded else {
            panic!("expected clips");
        };
        let mut lengths = Vec::new();
        for entry in &entries {
            match &entry.data {
                CopiedClipData::Audio(clip) => lengths.push(clip.length_ticks),
                CopiedClipData::Midi(clip) => lengths.push(clip.length_ticks),
            }
        }
        assert_eq!(
            lengths,
            vec![
                960 * daw_core::MAX_LOOP_ITERATIONS_PER_CLIP,
                480 * daw_core::MAX_LOOP_ITERATIONS_PER_CLIP
            ],
            "looped lengths clamp to cycle * iteration cap on decode"
        );
    }

    #[test]
    fn safe_paste_requires_the_whole_phrase_to_fit_before_growing_a_clip() {
        let mut p = crate::empty_project();
        let row = p.tracks[0].id;
        let id = p.add_clip(row, "Phrase", 0, 960).unwrap();
        p.add_note(row, id, 60, 100, 0, 120).unwrap();
        p.add_note(row, id, 62, 100, 480, 120).unwrap();
        let before = p.clone();
        let notes = &before.clip(row, id).unwrap().notes;
        let placed = paste_notes(&mut p, row, id, u64::MAX - 500, notes);
        assert!(placed.ids.is_empty());
        assert_eq!(p, before);
    }

    #[test]
    fn safe_paste_checks_the_whole_selection_before_placing_any_row() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let id = project.add_clip(track, "Phrase", 0, 960).unwrap();
        let Some(ClipboardItem::Clips(mut clips)) =
            ClipboardItem::from_clips(&project, &[(track, SelectedClip::Midi(id))])
        else {
            panic!("expected MIDI clip");
        };
        clips.push(clips[0].clone());
        clips[1].track_offset = daw_core::MAX_TRACKS;
        let before = project.clone();
        assert!(paste_clips(&mut project, track, 1920, &clips).is_err());
        assert_eq!(project, before);
        assert!(ClipboardItem::decode(&ClipboardItem::Clips(clips).encode()).is_none());
    }

    #[test]
    fn safe_paste_applies_the_same_note_and_loop_rules_to_menu_and_system_paste() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let id = project.add_clip(track, "Phrase", 0, 960).unwrap();
        project.add_note(track, id, 60, 100, 0, 120).unwrap();
        project.set_clip_looped(track, id, true);
        let Some(ClipboardItem::Clips(mut clips)) =
            ClipboardItem::from_clips(&project, &[(track, SelectedClip::Midi(id))])
        else {
            panic!("expected MIDI clip");
        };
        let CopiedClipData::Midi(source) = &mut clips[0].data else {
            unreachable!()
        };
        // A clip from an older project one cycle over the current limit.
        source.length_ticks = 960 * (MAX_LOOP_ITERATIONS_PER_CLIP + 1);
        source.notes[0].velocity = 0;
        source.notes[0].channel = Some(16);
        source.notes[0].pitch = 128;
        source.notes[0].duration_ticks = 0;
        let item = ClipboardItem::Clips(clips);
        let decoded = ClipboardItem::decode(&item.encode()).unwrap();
        for entry in [item, decoded] {
            let ClipboardItem::Clips(entries) = entry else {
                unreachable!()
            };
            let placed = paste_clips(&mut project, track, 1920, &entries).unwrap();
            let SelectedClip::Midi(new) = placed[0].1 else {
                unreachable!()
            };
            let clip = project.clip(track, new).unwrap();
            let note = clip.notes[0];
            assert_eq!(
                (note.pitch, note.velocity, note.channel, note.duration_ticks),
                (127, 1, Some(15), 1)
            );
            assert_eq!(clip.length_ticks, 960 * MAX_LOOP_ITERATIONS_PER_CLIP);
        }
    }

    #[test]
    fn clipboard_text_round_trips_and_rejects_foreign_text() {
        let item = ClipboardItem::Notes(vec![MidiNote {
            channel: None,
            id: 7,
            pitch: 60,
            velocity: 90,
            start_tick: 0,
            duration_ticks: 240,
        }]);
        assert_eq!(ClipboardItem::decode(&item.encode()), Some(item));
        assert_eq!(ClipboardItem::decode("hello"), None);
    }

    #[test]
    fn pasted_notes_get_new_ids_and_fit_inside_the_clip() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let a = project.add_note(track, clip, 60, 100, 480, 480).unwrap();
        let b = project.add_note(track, clip, 64, 100, 960, 480).unwrap();
        let Some(ClipboardItem::Notes(notes)) =
            ClipboardItem::from_notes(&project, track, clip, &[a, b])
        else {
            panic!("expected notes");
        };
        assert_eq!(notes[0].start_tick, 0);
        assert_eq!(notes[1].start_tick, 480);

        // Pasting at 1_440 runs past the 1_920-tick clip: it grows to the next bar (3_840).
        let pasted = paste_notes(&mut project, track, clip, 1_440, &notes);
        assert_eq!(pasted.ids.len(), 2);
        assert_eq!(pasted.extended_to, Some(3_840));
        assert_eq!(project.clip(track, clip).unwrap().length_ticks, 3_840);
        let second = project
            .clip(track, clip)
            .unwrap()
            .notes
            .iter()
            .find(|n| n.id == pasted.ids[1])
            .unwrap();
        assert_eq!((second.start_tick, second.duration_ticks), (1_920, 480));
        assert!(!pasted.ids.contains(&a) && !pasted.ids.contains(&b));
    }

    #[test]
    fn pasted_note_near_the_tick_limit_saturates_the_bar_growth() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let notes = vec![MidiNote {
            channel: None,
            id: 9,
            pitch: 60,
            velocity: 90,
            start_tick: u64::MAX - 100,
            duration_ticks: 50,
        }];
        // Rounding the end up to the next bar must saturate, not overflow.
        let pasted = paste_notes(&mut project, track, clip, 0, &notes);
        assert_eq!(pasted.extended_to, Some(u64::MAX));
        assert_eq!(project.clip(track, clip).unwrap().length_ticks, u64::MAX);
    }

    #[test]
    fn pasted_clip_is_an_independent_copy() {
        let mut project = crate::empty_project();
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "A", 0, 1_920).unwrap();
        let note = project.add_note(track, clip, 60, 100, 0, 480).unwrap();
        let Some(ClipboardItem::Clips(copied)) =
            ClipboardItem::from_clips(&project, &[(track, SelectedClip::Midi(clip))])
        else {
            panic!("expected clips");
        };
        let pasted = paste_clips(&mut project, track, 3_840, &copied).unwrap();
        let [(_, SelectedClip::Midi(copy))] = pasted[..] else {
            panic!("expected one MIDI clip");
        };
        let copy = project.clip(track, copy).unwrap();
        assert_eq!(copy.start_tick, 3_840);
        assert_ne!(copy.id, clip);
        assert_ne!(copy.notes[0].id, note);
    }

    #[test]
    fn clips_never_land_on_return_tracks() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let ret = project.add_return_track("Reverb").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let Some(ClipboardItem::Clips(copied)) = ClipboardItem::from_clips(&project, &[(t1, a)])
        else {
            panic!("expected clips");
        };
        // Pasting with the return selected falls back to the instrument track.
        let pasted = paste_clips(&mut project, ret, 3_840, &copied).unwrap();
        assert_eq!(pasted.len(), 1);
        assert_eq!(pasted[0].0, t1);
        assert!(project.track(ret).unwrap().clips.is_empty());
        // Moving down onto the return is refused, as is a direct move.
        assert!(move_clips(&mut project, &[(t1, a)], 0, 1, false).is_none());
        assert!(!a.move_to(&mut project, t1, ret, 0));
        assert!(project.track(ret).unwrap().clips.is_empty());
    }

    #[test]
    fn clip_groups_keep_their_shape_through_copy_duplicate_and_move() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let t3 = project.add_track("Keys").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 1_920, 1_920).unwrap());
        let b = SelectedClip::Midi(project.add_clip(t2, "B", 3_840, 3_840).unwrap());
        let group = [(t1, a), (t2, b)];
        assert_eq!(group_span(&project, &group), Some((1_920, 7_680)));

        // Paste onto track 2 at tick 0: A lands on t2 at 0, B on t3 at 1_920.
        let Some(ClipboardItem::Clips(copied)) = ClipboardItem::from_clips(&project, &group) else {
            panic!("expected clips");
        };
        let pasted = paste_clips(&mut project, t2, 0, &copied).unwrap();
        let starts: Vec<_> = pasted
            .iter()
            .map(|&(track, clip)| (track, clip.bounds(&project, track).unwrap().0))
            .collect();
        assert_eq!(starts, vec![(t2, 0), (t3, 1_920)]);
        // Pasting at the last track clamps lower rows onto it.
        let pasted = paste_clips(&mut project, t3, 0, &copied).unwrap();
        assert!(pasted.iter().all(|&(track, _)| track == t3));

        // Duplicate shifts the group by its span (7_680 - 1_920 = 5_760).
        let dup = duplicate_clips(&mut project, &group, false).unwrap();
        assert_eq!(dup[0].1.bounds(&project, dup[0].0).unwrap().0, 7_680);
        assert_eq!(dup[1].1.bounds(&project, dup[1].0).unwrap().0, 9_600);

        // Move down one track and left past zero: clamped so A starts at 0.
        let moved = move_clips(&mut project, &group, -10_000, 1, false).unwrap();
        assert_eq!(moved, vec![(t2, a), (t3, b)]);
        assert_eq!(a.bounds(&project, t2).unwrap().0, 0);
        assert_eq!(b.bounds(&project, t3).unwrap().0, 1_920);
        // Moving below the last track is refused and leaves clips in place.
        assert!(move_clips(&mut project, &moved, 0, 1, false).is_none());
        assert_eq!(a.bounds(&project, t2).unwrap().0, 0);

        assert_eq!(delete_clips(&mut project, &moved, false), 2);
        assert!(
            project
                .clip(
                    t2,
                    match a {
                        SelectedClip::Midi(id) => id,
                        _ => 0,
                    }
                )
                .is_none()
        );
    }

    #[test]
    fn cut_preserves_compatible_automation_and_rejects_partial_pastes() {
        let mut project = crate::empty_project();
        let src = project.tracks[0].id;
        let dst = project.add_track("Bass").unwrap();
        let bus = project.add_return_track("Room").unwrap();
        let first = project.add_clip(src, "Intro", 960, 960).unwrap();
        let second = project.add_clip(src, "Verse", 2880, 960).unwrap();
        let group = [
            (src, SelectedClip::Midi(first)),
            (src, SelectedClip::Midi(second)),
        ];
        for track in [src, dst] {
            let row = project.track_mut(track).unwrap();
            row.send_automation.push(daw_core::SendLane {
                return_id: bus,
                lane: AutomationLane::default(),
            });
            row.clap_effects.push(daw_core::ClapPluginConfig {
                plugin_id: if track == src { "eq" } else { "delay" }.into(),
                ..Default::default()
            });
            row.param_automation.push(daw_core::ParamLane {
                slot: 1,
                param_id: 42,
                ..Default::default()
            });
        }
        let row = project.track_mut(src).unwrap();
        row.pan_automation.insert_point(1000, -0.25);
        row.send_automation[0].lane.insert_point(3000, 0.75);
        row.param_automation[0].lane.insert_point(3200, 0.5);
        let item = ClipboardItem::for_cut(&project, &group).unwrap();
        let Some(ClipboardItem::Clips(clips)) = ClipboardItem::decode(&item.encode()) else {
            panic!("clipboard did not round trip");
        };
        assert_eq!(delete_clips(&mut project, &group, true), 2);
        let before = project.clone();
        // Second clip has the wrong plug-in. The first must not paste either.
        assert!(paste_clips(&mut project, dst, 0, &clips).is_err());
        assert_eq!(project, before);
        project.track_mut(dst).unwrap().clap_effects[0].plugin_id = "eq".into();
        assert_eq!(paste_clips(&mut project, dst, 0, &clips).unwrap().len(), 2);
        let row = project.track(dst).unwrap();
        assert_eq!(row.pan_automation.points[0].tick, 40);
        assert_eq!(row.pan_automation.points[0].value, -0.25);
        assert_eq!(row.send_automation[0].lane.points[0].tick, 2040);
        assert_eq!(row.param_automation[0].lane.points[0].tick, 2240);
        assert!(!row.param_automation[0].lane.enabled);
    }

    #[test]
    fn automation_follows_clips_on_move_duplicate_and_delete() {
        let mut project = crate::empty_project();
        let t1 = project.tracks[0].id;
        let t2 = project.add_track("Bass").unwrap();
        let a = SelectedClip::Midi(project.add_clip(t1, "A", 0, 1_920).unwrap());
        let point = |tick| daw_core::AutomationPoint {
            tick,
            value: 0.5,
            curve: 0.0,
        };
        project.track_mut(t1).unwrap().volume_automation.points = vec![point(0), point(960)];
        project.track_mut(t1).unwrap().volume_automation.enabled = true;
        let ticks = |p: &Project, t: u64| -> Vec<u64> {
            p.track(t)
                .unwrap()
                .volume_automation
                .points
                .iter()
                .map(|pt| pt.tick)
                .collect()
        };

        // Move down a track and right 960: points in the clip span follow.
        let moved = move_clips(&mut project, &[(t1, a)], 960, 1, true).unwrap();
        assert_eq!(moved, vec![(t2, a)]);
        assert_eq!(ticks(&project, t1), Vec::<u64>::new());
        assert_eq!(ticks(&project, t2), vec![960, 1_920]);

        // Duplicate: copies land after the group span (ends 2880) with points.
        let dup = duplicate_clips(&mut project, &moved, true).unwrap();
        assert_eq!(dup.len(), 1);
        assert_eq!(ticks(&project, t2), vec![960, 1_920, 2_880, 3_840]);

        // Delete with follow removes the moved clip's points (960..2880 span
        // on t2 after the earlier move: points at 960 and 1920).
        assert_eq!(delete_clips(&mut project, &moved, true), 1);
        assert_eq!(ticks(&project, t2), vec![2_880, 3_840]);
    }
}
