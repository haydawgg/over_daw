//! Copy / cut / paste / duplicate / select-all shortcuts shared by the Arrangement and
//! Piano Roll.
//!
//! Copied items go to the system clipboard as tagged JSON (so Ctrl+V works across
//! OverDAW windows) and to an in-app slot so menu "Paste" works without reading the
//! OS clipboard (egui only delivers clipboard text through a Ctrl+V `Paste` event).

use daw_core::{AudioClip, Clip, MAX_LOOP_ITERATIONS_PER_CLIP, MidiNote, Project};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::SelectedClip;

const HEADER: &str = "OverDAW clipboard v2\n";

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
        let body = text.strip_prefix(HEADER)?;
        let mut item: Self = serde_json::from_str(body).ok()?;
        // Foreign clipboard JSON (or a NaN that serialized as 1e999) must
        // not smuggle non-finite floats into pasted audio clips, and a
        // looped clip's length must respect the playback iteration cap
        // (an uncapped length/cycle would freeze the timeline painters).
        if let Self::Clips(clips) = &mut item {
            for copied in clips {
                let (looped, cycle, length) = match &mut copied.data {
                    CopiedClipData::Midi(clip) => {
                        (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
                    }
                    CopiedClipData::Audio(clip) => {
                        (clip.looped, clip.loop_cycle_ticks(), &mut clip.length_ticks)
                    }
                };
                if looped {
                    *length = (*length).min(cycle.saturating_mul(MAX_LOOP_ITERATIONS_PER_CLIP));
                }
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
            entries.push((index, start, data));
        }
        let top = entries.iter().map(|e| e.0).min()?;
        let first = entries.iter().map(|e| e.1).min()?;
        Some(Self::Clips(
            entries
                .into_iter()
                .map(|(index, start, data)| CopiedClip {
                    track_offset: index - top,
                    start_offset: start - first,
                    data,
                })
                .collect(),
        ))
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
                egui::Event::Paste(text) => paste_text = Some(text.clone()),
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
/// giving every clip and note fresh ids. Rows below the last track land on the last track.
pub(crate) fn paste_clips(
    project: &mut Project,
    track: u64,
    tick: u64,
    clips: &[CopiedClip],
) -> Vec<ClipRef> {
    let Some(top) = project.tracks.iter().position(|t| t.id == track) else {
        return Vec::new();
    };
    if project.tracks[top].is_frozen() {
        return Vec::new();
    }
    let last = project.tracks.len() - 1;
    let mut pasted = Vec::with_capacity(clips.len());
    let tempo = project.tempo_map();
    for entry in clips {
        // Return tracks take no clips: use the nearest instrument track instead.
        let wanted = (top + entry.track_offset).min(last);
        let Some(index) = (0..=last)
            .filter(|&i| project.tracks[i].accepts_clips())
            .min_by_key(|&i| (i.abs_diff(wanted), i < wanted))
        else {
            continue;
        };
        let start = tick.saturating_add(entry.start_offset);
        let selected = match &entry.data {
            CopiedClipData::Midi(source) => {
                let mut clip = source.clone();
                clip.id = project.allocate_id();
                clip.start_tick = start;
                clip.reassign_note_ids(|| project.allocate_id());
                let selected = SelectedClip::Midi(clip.id);
                project.tracks[index].clips.push(clip);
                selected
            }
            CopiedClipData::Audio(source) => {
                let mut clip = source.clone();
                clip.id = project.allocate_id();
                clip.retime(&tempo, &tempo, start);
                let selected = SelectedClip::Audio(clip.id);
                project.tracks[index].audio_clips.push(clip);
                selected
            }
        };
        pasted.push((project.tracks[index].id, selected));
    }
    pasted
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
) -> Vec<ClipRef> {
    let (Some((group_start, end)), Some(ClipboardItem::Clips(copied))) = (
        group_span(project, clips),
        ClipboardItem::from_clips(project, clips),
    ) else {
        return Vec::new();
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
    let pasted = top.map_or_else(Vec::new, |track| paste_clips(project, track, end, &copied));
    if follow_automation {
        let delta = end as i64 - group_start as i64;
        for (track, start, len) in spans {
            project.duplicate_automation_in_span(track, track, start, start + len, delta);
        }
    }
    pasted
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
            project.remove_automation_in_span(track, start, start + len);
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
    let end = notes
        .iter()
        .map(|note| tick.saturating_add(note.end_tick()))
        .max()
        .unwrap_or(0);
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
        let pasted = paste_clips(&mut project, track, 3_840, &copied);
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
        let pasted = paste_clips(&mut project, ret, 3_840, &copied);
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
        let pasted = paste_clips(&mut project, t2, 0, &copied);
        let starts: Vec<_> = pasted
            .iter()
            .map(|&(track, clip)| (track, clip.bounds(&project, track).unwrap().0))
            .collect();
        assert_eq!(starts, vec![(t2, 0), (t3, 1_920)]);
        // Pasting at the last track clamps lower rows onto it.
        let pasted = paste_clips(&mut project, t3, 0, &copied);
        assert!(pasted.iter().all(|&(track, _)| track == t3));

        // Duplicate shifts the group by its span (7_680 - 1_920 = 5_760).
        let dup = duplicate_clips(&mut project, &group, false);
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
        let dup = duplicate_clips(&mut project, &moved, true);
        assert_eq!(dup.len(), 1);
        assert_eq!(ticks(&project, t2), vec![960, 1_920, 2_880, 3_840]);

        // Delete with follow removes the moved clip's points (960..2880 span
        // on t2 after the earlier move: points at 960 and 1920).
        assert_eq!(delete_clips(&mut project, &moved, true), 1);
        assert_eq!(ticks(&project, t2), vec![2_880, 3_840]);
    }
}
