use super::*;
use crate::edit::{CommitKind, CommitOutcome, EditLog};
use crate::steps::{Hit, Pattern};

const BAR: u64 = 3840;

/// A keys part in bars 1-2, linked at bars 5-6 and 9-10, with a pedal.
struct Song {
    p: Project,
    log: EditLog,
    track: u64,
    copies: [u64; 3],
}

impl Song {
    fn new() -> Self {
        let mut p = Project::default();
        p.tracks.clear();
        let track = p.add_track("Keys").unwrap();
        let a = p.add_clip(track, "Chorus", 0, 2 * BAR).unwrap();
        for (i, pitch) in [60, 64, 67, 72].into_iter().enumerate() {
            p.add_note(track, a, pitch, 90, i as u64 * 1920, 960)
                .unwrap();
        }
        p.add_control_point(track, a, MidiControlKind::ControlChange(64), 100, 127)
            .unwrap();
        let mut song = Self {
            p,
            log: EditLog::default(),
            track,
            copies: [a, 0, 0],
        };
        for i in 1..3 {
            song.copies[i] = song.place(a, i as u64 * 4 * BAR);
        }
        let copies = song.copies;
        song.edit(|p| assert_eq!(p.link_phrases(&copies), Ok(3)));
        song
    }

    fn place(&mut self, clip: u64, at: u64) -> u64 {
        let t = self.track;
        self.p
            .place_timeline_clip(t, TimelineClip::Midi(clip), t, at, ClipPlacement::Copy)
            .unwrap()
    }

    /// One command, committed the way the app does it.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Project) -> R) -> (R, PhraseNews) {
        let before = self.p.clone();
        let result = f(&mut self.p);
        let outcome = self
            .log
            .commit(&before, &mut self.p, CommitKind::Immediate, None);
        assert_ne!(outcome, CommitOutcome::Unchanged);
        self.check();
        (result, self.log.take_phrase_news())
    }

    fn undo(&mut self) {
        self.p = self.log.undo_project(&self.p).unwrap();
        self.check();
    }

    fn clip(&self, i: usize) -> &Clip {
        self.p.clip(self.track, self.copies[i]).unwrap()
    }

    fn pitches(&self, i: usize) -> Vec<u8> {
        self.clip(i).notes.iter().map(|n| n.pitch).collect()
    }

    /// Linked clips are alike, exist once, and share no event ID.
    fn check(&self) {
        check(&self.p);
    }
}

fn check(p: &Project) {
    let mut seen = HashSet::new();
    let all: HashMap<u64, &Clip> = p
        .tracks
        .iter()
        .flat_map(|t| &t.clips)
        .map(|c| (c.id, c))
        .collect();
    for link in p.phrase_links.iter() {
        for id in &link.clips {
            assert!(seen.insert(*id), "clip {id} is linked twice");
            assert!(all[id].same_phrase(all[&link.clips[0]]), "copies differ");
        }
    }
    let mut events = HashSet::new();
    for clip in all.values() {
        for note in clip.notes.iter().chain(&clip.trimmed_notes) {
            // Both halves of a trimmed note keep one ID.
            assert!(events.insert(note.id) || clip.offset_ticks > 0);
        }
    }
}

fn heard(p: &Project) -> Vec<(u64, u8, u64)> {
    let mut notes: Vec<_> = p
        .tracks
        .iter()
        .flat_map(|t| &t.clips)
        .filter(|c| !c.muted)
        .flat_map(|c| {
            c.effective_note_occurrences()
                .into_iter()
                .map(|(n, from, to)| (c.start_tick + from, n.pitch, c.start_tick + to))
        })
        .collect();
    notes.sort_unstable();
    notes
}

#[test]
fn a_note_edit_in_any_copy_reaches_all_and_undoes_as_one_step() {
    let mut s = Song::new();
    let steps = s.log.undo_len();
    let own = s.clip(0).notes[0].id;
    let (t, edited) = (s.track, s.copies[1]);
    let note = s.clip(1).notes[0].id;
    let (_, news) = s.edit(|p| p.move_note(t, edited, note, 240, 62));
    for i in 0..3 {
        assert_eq!(s.pitches(i), [62, 64, 67, 72]);
        assert_eq!(s.clip(i).notes[0].start_tick, 240);
    }
    assert_eq!(s.clip(0).notes[0].id, own, "copies keep their own note IDs");
    assert_eq!(news.followed.len(), 2);
    assert_eq!(news.message(), None, "following is not news");
    assert_eq!(s.log.undo_len(), steps + 1);
    s.undo();
    assert_eq!(s.pitches(0), [60, 64, 67, 72]);
    s.p = s.log.redo_project(&s.p).unwrap();
    s.check();
    assert_eq!(s.pitches(2), [62, 64, 67, 72]);
}

#[test]
fn note_tools_and_controllers_follow() {
    let mut s = Song::new();
    let (t, id) = (s.track, s.copies[2]);
    s.edit(|p| p.transpose_clip(t, id, 5));
    assert_eq!(s.pitches(0), [65, 69, 72, 77]);
    s.edit(|p| p.reverse_notes(t, id, &[]));
    assert!(s.clip(0).same_phrase(s.clip(2)));
    s.edit(|p| p.add_control_point(t, id, MidiControlKind::PitchBend, 480, 900));
    assert_eq!(
        s.clip(1).control_events.len(),
        s.clip(2).control_events.len()
    );
    s.edit(|p| p.clear_clip(t, id));
    assert!(s.clip(0).notes.is_empty() && s.clip(0).control_events.is_empty());
    assert_eq!(s.p.linked_copies(id).len(), 3);
}

#[test]
fn deleting_or_resizing_one_copy_keeps_the_others_linked() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    // Shorter: it plays less of the phrase, and nothing is lost behind the edge.
    let (_, news) = s.edit(|p| p.resize_clip(t, b, BAR));
    assert_eq!(news, PhraseNews::default());
    assert_eq!(s.p.linked_copies(a).len(), 3);
    assert_eq!(s.clip(1).effective_note_occurrences().len(), 2);
    let note = s.clip(0).notes[3].id;
    s.edit(|p| p.move_note(t, a, note, 5760, 76));
    assert_eq!(s.clip(1).length_ticks, BAR);
    s.edit(|p| p.resize_clip(t, b, 2 * BAR));
    assert_eq!(s.pitches(1), [60, 64, 67, 76]);
    // Edited while short: the rest of the phrase stays in the longer copies.
    s.edit(|p| p.resize_clip(t, b, BAR));
    let note = s.clip(1).notes[0].id;
    s.edit(|p| p.delete_notes(t, b, &[note]));
    assert_eq!(s.pitches(2), [64, 67, 76]);

    let (_, news) = s.edit(|p| p.delete_clip(t, b));
    assert_eq!(news.message(), None);
    assert_eq!(s.p.linked_copies(a), [a, c]);
    s.edit(|p| p.transpose_clip(t, c, 1));
    assert_eq!(s.pitches(0), [65, 68, 77]);
    s.undo();
    s.undo();
    assert_eq!(s.p.linked_copies(b).len(), 3);
}

#[test]
fn looping_moving_muting_and_naming_stay_with_the_copy() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    let other = s.p.add_track("Strings").unwrap();
    s.edit(|p| {
        p.set_clip_looped(t, b, true);
        p.resize_clip(t, b, 4 * BAR);
        let clip = p.clip_mut(t, b).unwrap();
        (clip.muted, clip.color, clip.name) = (true, Some(2), "Outro".into());
    });
    let to = 20 * BAR;
    s.edit(|p| p.place_timeline_clip(t, TimelineClip::Midi(b), other, to, ClipPlacement::Move));
    assert_eq!(s.p.linked_copies(a).len(), 3);
    s.edit(|p| p.transpose_clip(t, a, 2));
    let moved = s.p.clip(other, b).unwrap();
    assert_eq!(moved.notes[0].pitch, 62, "a copy follows on another track");
    assert_eq!((moved.start_tick, moved.length_ticks), (to, 4 * BAR));
    assert!(moved.muted && moved.looped && moved.name == "Outro");
    assert!(!s.clip(0).muted && !s.clip(0).looped);
    s.edit(|p| p.delete_track(other));
    assert_eq!(s.p.linked_copies(a).len(), 2);
}

#[test]
fn cutting_a_copy_up_makes_only_that_copy_independent() {
    type Cut = fn(&mut Project, u64, u64);
    let cuts: [(&str, Cut); 5] = [
        ("split", |p, t, c| {
            p.split_midi_clip(t, c, 5 * BAR).unwrap();
        }),
        ("front trim", |p, t, c| {
            let mut next = p.next_id;
            p.clip_mut(t, c).unwrap().trim_left_with(5 * BAR, &mut || {
                next += 1;
                next
            });
            p.next_id = next + 1;
        }),
        ("insert bars", |p, _, _| {
            assert!(p.insert_time(5 * BAR, BAR));
        }),
        ("delete bars", |p, _, _| {
            assert!(p.delete_time(5 * BAR, 6 * BAR));
        }),
        ("delete first bar", |p, _, _| {
            assert!(p.delete_time(4 * BAR, 5 * BAR));
        }),
    ];
    for (name, cut) in cuts {
        let mut s = Song::new();
        let (t, [a, b, c]) = (s.track, s.copies);
        let (_, news) = s.edit(|p| cut(p, t, b));
        assert_eq!(s.p.linked_copies(a), [a, c], "{name}");
        assert!(s.p.linked_copies(b).is_empty(), "{name}");
        assert_eq!(s.pitches(0), [60, 64, 67, 72], "{name}");
        assert_eq!(s.pitches(2), [60, 64, 67, 72], "{name}");
        assert_eq!(
            news.message().unwrap(),
            "“Chorus” is independent now · 2 others stay linked",
            "{name}"
        );
        s.undo();
        assert_eq!(s.p.linked_copies(b).len(), 3, "{name}");
    }
}

#[test]
fn joining_leaves_the_other_copies_alone() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    let fill = s.p.add_clip(t, "Fill", 6 * BAR, BAR).unwrap();
    s.p.add_note(t, fill, 40, 90, 0, 480).unwrap();
    let (_, news) = s.edit(|p| p.join_clips(t, &[b, fill]).unwrap());
    assert_eq!(s.pitches(1), [60, 64, 67, 72, 40]);
    assert_eq!(s.pitches(0), [60, 64, 67, 72]);
    assert_eq!(s.p.linked_copies(a), [a, c]);
    assert!(news.message().unwrap().contains("independent"));
}

#[test]
fn copies_of_a_linked_clip_stay_linked_and_a_new_track_gets_its_own_set() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    s.edit(|p| p.add_section(4 * BAR, "Chorus 2"));
    s.edit(|p| p.add_section(8 * BAR, "Chorus 3"));
    let marker = s.p.markers[0].id;
    let before = heard(&s.p).len();
    s.edit(|p| p.duplicate_section(marker));
    assert_eq!(s.p.linked_copies(a).len(), 4, "a copied section joins in");
    assert_eq!(heard(&s.p).len(), before + 4);
    s.edit(|p| p.transpose_clip(t, a, 1));
    s.edit(|p| p.swap_section(marker, true).unwrap());
    assert_eq!(s.p.linked_copies(b).len(), 4, "moving keeps links");
    // Only part of a linked clip fits the copied bars: not the phrase.
    s.edit(|p| p.copy_time_to(0, BAR, 30 * BAR));
    assert_eq!(s.p.linked_copies(a).len(), 4);

    let (copy, _) = s.edit(|p| p.duplicate_track(t).unwrap());
    let (first, second) = {
        let clips = &s.p.track(copy).unwrap().clips;
        (clips[0].id, clips[1].id)
    };
    assert_eq!(s.p.linked_copies(first).len(), 4);
    assert!(!s.p.linked_copies(first).contains(&a));
    s.edit(|p| p.transpose_clip(copy, first, 12));
    assert_eq!(s.p.clip(copy, second).unwrap().notes[0].pitch, 73);
    assert_eq!(s.pitches(0)[0], 61);
}

#[test]
fn a_looped_copy_in_a_copied_section_sounds_the_same() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    s.edit(|p| {
        p.set_clip_looped(t, b, true);
        p.resize_clip(t, b, 3 * BAR)
    });
    let part = |p: &Project, from: u64| -> Vec<_> {
        heard(p)
            .into_iter()
            .filter(|n| (from..from + 4 * BAR).contains(&n.0))
            .map(|(on, pitch, off)| (on - from, pitch, off - from))
            .collect()
    };
    let original = part(&s.p, 4 * BAR);
    s.edit(|p| p.duplicate_time(4 * BAR, 8 * BAR));
    assert_eq!(part(&s.p, 8 * BAR), original);
    assert_eq!(s.p.linked_copies(a).len(), 4);
}

#[test]
fn cut_and_paste_returns_to_the_phrase_unless_it_changed() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    let phrase = s.p.phrase_of(b).unwrap();
    let clip = s.clip(1).clone();
    let paste = |p: &mut Project, mut clip: Clip, at: u64| {
        clip.id = p.allocate_id();
        clip.start_tick = at;
        clip.reassign_note_ids(|| p.allocate_id());
        let id = clip.id;
        p.track_mut(t).unwrap().clips.push(clip);
        (id, p.rejoin_phrase(phrase, id))
    };
    s.edit(|p| p.delete_clip(t, b));
    let ((_, joined), _) = s.edit(|p| paste(p, clip.clone(), 20 * BAR));
    assert!(joined);
    assert_eq!(s.p.linked_copies(a).len(), 3);
    // The phrase moved on: the old notes are what the user copied.
    s.edit(|p| p.transpose_clip(t, a, 3));
    let ((old, joined), _) = s.edit(|p| paste(p, clip.clone(), 24 * BAR));
    assert!(!joined && s.p.linked_copies(old).is_empty());
    assert_eq!(s.p.clip(t, old).unwrap().notes[0].pitch, 60);
    // Every copy cut, then pasted elsewhere: still one phrase.
    let all = s.p.linked_copies(a).to_vec();
    let clip = s.p.clip(t, c).unwrap().clone();
    s.edit(|p| all.iter().for_each(|&id| assert!(p.delete_clip(t, id))));
    assert!(s.p.phrase_links.is_empty());
    let ((x, _), _) = s.edit(|p| paste(p, clip.clone(), 0));
    let ((y, _), _) = s.edit(|p| paste(p, clip.clone(), 8 * BAR));
    assert_eq!(s.p.linked_copies(x), [x, y]);
}

#[test]
fn several_copies_edited_at_once_agree_or_part_openly() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    // The same change to a whole selection is one change to the phrase.
    let (_, news) = s.edit(|p| [a, b].map(|id| p.transpose_clip(t, id, 7)));
    assert_eq!(s.pitches(2)[0], 67);
    assert_eq!(news.message(), None);
    // Two different changes: both survive, and the app says which one left.
    let (_, news) = s.edit(|p| (p.transpose_clip(t, a, 1), p.transpose_clip(t, b, -1)));
    assert_eq!(
        (s.pitches(0)[0], s.pitches(1)[0], s.pitches(2)[0]),
        (68, 66, 68)
    );
    assert_eq!(s.p.linked_copies(a), [a, c]);
    assert_eq!(
        news.message().unwrap(),
        "“Chorus” changed differently and is independent now · 2 others stay linked"
    );
}

#[test]
fn a_phrase_that_grows_takes_full_copies_along_where_there_is_room() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    s.p.add_clip(t, "Next", 7 * BAR, BAR).unwrap();
    // Half speed doubles the clip; the copy at bar 5 is boxed in at bar 8.
    let (_, news) = s.edit(|p| p.scale_notes_time(t, a, &[], 2, 1));
    assert_eq!(s.clip(0).length_ticks, 4 * BAR);
    assert_eq!(s.clip(2).length_ticks, 4 * BAR);
    assert_eq!(s.clip(1).length_ticks, 2 * BAR);
    assert_eq!(s.p.linked_copies(b).len(), 3);
    assert_eq!(news.cramped, [b]);
    assert_eq!(
        news.message().unwrap(),
        "1 linked copy has no room to grow, so it stops early"
    );
    // A recorded overdub past the end grows the clip in the same edit.
    s.edit(|p| {
        p.add_note(t, c, 90, 90, 4 * BAR, 960).unwrap();
        p.resize_clip(t, c, 5 * BAR)
    });
    assert_eq!(s.clip(0).notes.len(), 5);
}

#[test]
fn loops_scale_together() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    s.edit(|p| {
        for id in [a, b, c] {
            p.set_clip_looped(t, id, true);
        }
        p.resize_clip(t, b, 3 * BAR)
    });
    s.edit(|p| p.scale_notes_time(t, a, &[], 1, 2));
    assert_eq!(s.p.linked_copies(a).len(), 3);
    for i in 0..3 {
        assert_eq!(s.clip(i).loop_cycle_ticks(), BAR);
    }
    assert_eq!(s.clip(2).length_ticks, BAR, "same shape follows");
    assert_eq!(s.clip(1).length_ticks, 3 * BAR, "its own length stays");
}

#[test]
fn step_patterns_follow_including_their_length() {
    let mut p = Project::default();
    p.tracks.clear();
    let t = p.add_track("Drums").unwrap();
    let a = p.add_pattern(t, 0).unwrap();
    let mut log = EditLog::default();
    let ids = [8, 16].map(|bar| {
        p.place_timeline_clip(t, TimelineClip::Midi(a), t, bar * BAR, ClipPlacement::Copy)
            .unwrap()
    });
    p.link_phrases(&[a, ids[0], ids[1]]).unwrap();
    p.set_clip_looped(t, ids[1], true);
    p.resize_clip(t, ids[1], 4 * BAR);
    let mut edit = |p: &mut Project, change: &dyn Fn(&mut Pattern)| {
        let before = p.clone();
        let mut pattern = *p.clip(t, a).unwrap().pattern.clone().unwrap();
        change(&mut pattern);
        assert!(p.update_pattern(t, a, pattern));
        log.commit(&before, p, CommitKind::Immediate, None);
        check(p);
        assert_eq!(log.take_phrase_news().message(), None);
        assert_eq!(p.linked_copies(a).len(), 3);
        for id in [a, ids[0], ids[1]] {
            assert!(p.clip(t, id).unwrap().pattern_in_sync(), "still steps");
        }
    };
    edit(&mut p, &|pattern| {
        pattern.set(0, 0, 2, Some(Hit::default()));
        pattern.set(0, 1, 4, Some(Hit::default()));
    });
    assert_eq!(p.clip(t, ids[0]).unwrap().notes.len(), 2);
    let full = p.clip(t, a).unwrap().length_ticks;
    for steps in [32, 64, 16] {
        edit(&mut p, &|pattern| pattern.length = steps);
        let expected = full * steps as u64 / 16;
        assert_eq!(p.clip(t, ids[0]).unwrap().length_ticks, expected);
        assert_eq!(p.clip(t, ids[1]).unwrap().loop_cycle_ticks(), expected);
        assert_eq!(p.clip(t, ids[1]).unwrap().length_ticks, 4 * BAR);
    }
}

#[test]
fn takes_belong_to_the_phrase() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    // Record over one copy: it stacks into a new clip, the rest stay linked.
    let (_, news) = s.edit(|p| {
        let new = p.add_clip(t, "Recorded MIDI", 4 * BAR, 2 * BAR).unwrap();
        p.add_note(t, new, 50, 80, 0, 960).unwrap();
        let replaced = p.replace_midi_under(t, new, (4 * BAR, 6 * BAR));
        assert_eq!(replaced.stacked_takes, 1);
    });
    assert_eq!(news.message(), None);
    assert_eq!(s.p.linked_copies(a).len(), 2);
    // A clip with takes can be linked, and its choice of take follows.
    let taken = s.p.track(t).unwrap().clips.last().unwrap().id;
    assert_ne!(taken, b);
    let copy = s.place(taken, 20 * BAR);
    s.edit(|p| p.link_phrases(&[taken, copy]).unwrap());
    s.edit(|p| p.set_midi_clip_take(t, taken, 0));
    let followed = s.p.clip(t, copy).unwrap();
    assert_eq!((followed.active_take, followed.notes.len()), (0, 4));
    s.edit(|p| p.transpose_clip(t, copy, 1));
    s.edit(|p| p.set_midi_clip_take(t, copy, 1));
    s.edit(|p| p.set_midi_clip_take(t, copy, 0));
    assert_eq!(s.p.clip(t, taken).unwrap().notes[0].pitch, 61);
}

#[test]
fn a_frozen_track_keeps_its_sound_and_leaves_the_phrase() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    let other = s.p.add_track("Pad").unwrap();
    s.edit(|p| p.place_timeline_clip(t, TimelineClip::Midi(b), other, 0, ClipPlacement::Move));
    let audio =
        s.p.add_audio_clip(other, "Frozen", "f.wav", 0, BAR)
            .unwrap();
    s.edit(|p| {
        let track = p.track_mut(other).unwrap();
        track.frozen = track.audio_clips.pop();
        assert_eq!(track.frozen.as_ref().unwrap().id, audio);
    });
    let (_, news) = s.edit(|p| p.transpose_clip(t, a, 1));
    assert_eq!(s.p.clip(other, b).unwrap().notes[0].pitch, 60);
    assert_eq!(
        news.message().unwrap(),
        "“Chorus” is on a frozen track and independent now · 2 others stay linked"
    );
}

#[test]
fn only_matching_clips_link_and_groups_merge() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    let (_, news) = s.edit(|p| p.make_independent(b));
    assert_eq!(
        news.message().unwrap(),
        "“Chorus” is independent now · 2 others stay linked"
    );
    s.edit(|p| p.transpose_clip(t, b, 1));
    assert_eq!(s.pitches(0)[0], 60);
    let before = s.p.clone();
    assert!(s.p.link_phrases(&[a, b]).is_err());
    assert!(s.p.link_phrases(&[a]).is_err());
    assert!(s.p.link_phrases(&[a, 999_999]).is_err());
    assert_eq!(s.p, before);
    s.edit(|p| p.transpose_clip(t, b, -1));
    let d = s.place(b, 30 * BAR);
    s.edit(|p| p.link_phrases(&[b, d]).unwrap());
    let ((), _) = s.edit(|p| assert_eq!(p.link_phrases(&[c, d]), Ok(4)));
    assert_eq!(s.p.phrase_links.len(), 1);
    assert_eq!(s.p.linked_copies(a).len(), 4);
}

#[test]
fn links_survive_saving_and_damage_costs_only_the_damaged_copy() {
    let mut s = Song::new();
    let (t, [a, b, c]) = (s.track, s.copies);
    s.edit(|p| p.resize_clip(t, b, BAR));
    let json = s.p.to_json_pretty().unwrap();
    let (loaded, notes) = Project::from_json_with_report(&json).unwrap();
    assert_eq!(loaded.phrase_links, s.p.phrase_links);
    assert_eq!(loaded.tracks, s.p.tracks);
    assert!(notes.is_empty(), "{notes:?}");

    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["tracks"][0]["clips"][1]["notes"][0]["pitch"] = 40.into();
    let (loaded, notes) = Project::from_json_with_report(&value.to_string()).unwrap();
    assert_eq!(loaded.linked_copies(a), [a, c]);
    assert!(loaded.linked_copies(b).is_empty());
    assert!(notes.iter().any(|n| n.contains("independent")), "{notes:?}");

    // A clip that is gone, listed twice, or alone; IDs that repeat.
    value["phrase_links"] = serde_json::json!([
        {"id": 5, "clips": [a, a, c, 777]}, {"id": 5, "clips": [b]}, {"id": 5, "clips": [a, b]}
    ]);
    let (loaded, _) = Project::from_json_with_report(&value.to_string()).unwrap();
    assert_eq!(loaded.phrase_links.len(), 1);
    assert_eq!(loaded.linked_copies(a), [a, c]);

    // Songs without links are written as before.
    let mut plain = s.p.clone();
    for id in [a, b, c] {
        assert!(plain.make_independent(id));
    }
    assert!(plain.phrase_links.is_empty());
    assert!(!plain.to_json_pretty().unwrap().contains("phrase_links"));
}

#[test]
fn a_reader_without_links_plays_the_same_notes() {
    let mut s = Song::new();
    let (t, [a, b, _]) = (s.track, s.copies);
    s.edit(|p| p.resize_clip(t, b, BAR));
    s.edit(|p| p.transpose_clip(t, a, 2));
    let mut value: serde_json::Value =
        serde_json::from_str(&s.p.to_json_pretty().unwrap()).unwrap();
    value.as_object_mut().unwrap().remove("phrase_links");
    let old = Project::from_json(&value.to_string()).unwrap();
    assert_eq!(heard(&old), heard(&s.p));
    assert_eq!(old.tracks, s.p.tracks);
}

#[test]
fn a_drag_and_an_open_automation_write_keep_links_and_one_step() {
    let mut s = Song::new();
    let (t, b) = (s.track, s.copies[1]);
    let original = s.p.clone();
    let steps = s.log.undo_len();
    s.log.begin_batch(s.p.clone());
    s.log.note_batch_change(true);
    for tick in [10, 20, 30] {
        s.log.begin_frame(Some(s.p.clone()));
        s.p.clip_mut(t, b).unwrap().notes[0].start_tick = tick;
        s.log.commit_frame(&mut s.p, true, false);
        s.check();
        assert_eq!(s.clip(0).notes[0].start_tick, tick);
    }
    s.p.track_mut(t).unwrap().volume = 0.3;
    // The batch began before the drag, so its "before" is three edits old.
    s.log.end_batch(&mut s.p);
    s.check();
    assert_eq!(s.p.linked_copies(b).len(), 3);
    assert_eq!(s.log.undo_len(), steps + 1);
    s.undo();
    assert_eq!(s.p.tracks, original.tracks);
}

#[test]
fn an_edit_too_large_to_save_leaves_every_copy_as_it_was() {
    let mut s = Song::new();
    let (t, a) = (s.track, s.copies[0]);
    let before = s.p.clone();
    // Fits once, but not three times.
    for i in 0..(crate::MAX_COMPILED_NOTE_EVENTS as u64 / 5) {
        s.p.add_note(t, a, 60, 80, i % (2 * BAR), 10);
    }
    let outcome = s.log.commit(&before, &mut s.p, CommitKind::Immediate, None);
    assert!(matches!(outcome, CommitOutcome::Rejected(_)));
    assert_eq!(s.p, before);
    assert_eq!(s.log.take_phrase_news(), PhraseNews::default());
}

/// Hundreds of random edits: links never disagree, the clip that was edited
/// always keeps exactly what the edit left there, clips outside the phrase are
/// untouched, and undoing everything returns the first song.
#[test]
fn random_edits_never_lose_a_change() {
    for seed in 1..=40_u64 {
        let mut s = Song::new();
        let original = s.p.clone();
        let start = s.log.undo_len();
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for _ in 0..40 {
            let t = s.track;
            let clips: Vec<Clip> = s.p.track(t).unwrap().clips.clone();
            if clips.is_empty() {
                break;
            }
            let clip = &clips[next(clips.len() as u64) as usize];
            let id = clip.id;
            let at = clip.start_tick + (next(8) + 1) * 960;
            let far = 40 * BAR + next(40) * BAR;
            let before = s.p.clone();
            let p = &mut s.p;
            match next(17) {
                0 => _ = p.transpose_clip(t, id, next(5) as i8 - 2),
                1 => _ = p.add_note(t, id, 50 + next(20) as u8, 90, next(8) * 480, 240),
                2 => {
                    let n = clip.notes.first().map(|n| n.id);
                    _ = p.delete_notes(t, id, &Vec::from_iter(n));
                }
                3 => _ = p.resize_clip(t, id, (next(6) + 1) * 1920),
                4 => _ = p.delete_clip(t, id),
                5 => _ = p.split_midi_clip(t, id, at),
                6 | 7 => {
                    let source = TimelineClip::Midi(id);
                    _ = p.place_timeline_clip(t, source, t, far, ClipPlacement::Copy);
                }
                8 => _ = p.move_clip(t, id, far),
                9 => _ = p.set_clip_looped(t, id, !clip.looped),
                10 => _ = p.scale_notes_time(t, id, &[], 1 + next(2), 1 + next(2)),
                11 => _ = p.insert_time(at, BAR),
                12 => _ = p.delete_time(at, at + BAR),
                13 => _ = p.make_independent(id),
                14 => _ = p.reverse_notes(t, id, &[]),
                15 => {
                    let mates: Vec<u64> = clips
                        .iter()
                        .filter(|c| c.same_phrase(clip))
                        .map(|c| c.id)
                        .collect();
                    _ = p.link_phrases(&mates);
                }
                _ => {
                    // Two clips changed at once, each its own way.
                    let other = clips[next(clips.len() as u64) as usize].id;
                    p.transpose_clip(t, id, 1);
                    p.add_note(t, other, 100, 90, 0, 240);
                }
            }
            let edited = s.p.clone();
            s.log.commit(&before, &mut s.p, CommitKind::Immediate, None);
            check(&s.p);
            let row = |p: &Project| -> HashMap<u64, Clip> {
                let clips = p.track(t).unwrap().clips.iter();
                clips.map(|c| (c.id, c.clone())).collect()
            };
            let (old, wanted, got) = (row(&before), row(&edited), row(&s.p));
            assert_eq!(wanted.len(), got.len(), "no clip appears or vanishes");
            for (id, clip) in &wanted {
                if old.get(id) != Some(clip) {
                    assert_eq!(
                        &got[id], clip,
                        "seed {seed}: an edited clip was overwritten"
                    );
                } else if edited.linked_copies(*id).is_empty() {
                    assert_eq!(&got[id], clip, "seed {seed}: an independent clip changed");
                }
            }
            let reopened = Project::from_json(&s.p.to_json_pretty().unwrap()).unwrap();
            assert_eq!(heard(&reopened), heard(&s.p));
            for id in got.keys() {
                assert_eq!(reopened.linked_copies(*id), s.p.linked_copies(*id));
            }
        }
        while s.log.undo_len() > start {
            s.undo();
        }
        assert_eq!(s.p.tracks, original.tracks);
        assert_eq!(s.p.phrase_links, original.phrase_links);
    }
}
