//! Song sections: each marker starts a section that runs to the next marker
//! (the last one to the end of the song). Sections are a view over markers,
//! so they need no storage of their own and every time edit that carries
//! markers (insert, delete, duplicate, move) carries sections too.

use super::*;

/// One song section, derived from the marker that starts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongSection {
    /// The marker that starts this section.
    pub marker_id: u64,
    pub name: String,
    pub start_tick: u64,
    /// Exclusive end: the next marker, or the end of the song.
    pub end_tick: u64,
}

impl SongSection {
    pub fn length_ticks(&self) -> u64 {
        self.end_tick.saturating_sub(self.start_tick)
    }
}

/// Names offered for new sections, in a common song order.
const SECTION_NAMES: [&str; 8] = [
    "Intro", "Verse", "Chorus", "Verse", "Chorus", "Bridge", "Chorus", "Outro",
];

impl Project {
    /// Where the music ends: the latest clip end on any track (0 when empty).
    pub fn content_end_tick(&self) -> u64 {
        self.tracks
            .iter()
            .flat_map(|track| {
                track
                    .clips
                    .iter()
                    .map(|clip| clip.start_tick.saturating_add(clip.length_ticks))
                    .chain(
                        track
                            .playback_audio_clips()
                            .iter()
                            .map(|clip| clip.end_tick()),
                    )
            })
            .max()
            .unwrap_or(0)
    }

    /// Exclusive end of the last section, including an unmarked song's
    /// implicit Start. Preserve at least one bar and finish on a bar line.
    pub fn sections_end_tick(&self) -> u64 {
        let last_start = self.markers.last().map_or(0, |marker| marker.tick);
        let meter = self.signature_map();
        let end = self.content_end_tick().max(meter.shift_bars(last_start, 1));
        let bar = meter.bar_tick(meter.bar_index(end));
        let rounded = if bar < end {
            meter.shift_bars(bar, 1)
        } else {
            end
        };
        // Bar arithmetic saturates at the end of time: a marker there must
        // still start a section that ends at or after it.
        rounded.max(end).max(last_start)
    }

    /// The song's sections in time order. The last runs to the end of the
    /// content rounded up to a whole bar (at least one bar long). Markers
    /// sharing a tick make one section, named after the later marker.
    pub fn sections(&self) -> Vec<SongSection> {
        if self.markers.is_empty() {
            return Vec::new();
        }
        let mut starts: Vec<&Marker> = Vec::with_capacity(self.markers.len());
        for marker in &self.markers {
            match starts.last_mut() {
                Some(last) if last.tick == marker.tick => *last = marker,
                _ => starts.push(marker),
            }
        }
        let song_end = self.sections_end_tick();
        starts
            .iter()
            .enumerate()
            .map(|(index, marker)| {
                let end_tick = starts.get(index + 1).map_or(song_end, |next| next.tick);
                SongSection {
                    marker_id: marker.id,
                    name: marker.name.clone(),
                    start_tick: marker.tick,
                    end_tick,
                }
            })
            .collect()
    }

    /// The section starting at `marker_id`'s marker.
    pub fn section(&self, marker_id: u64) -> Option<SongSection> {
        self.sections()
            .into_iter()
            .find(|section| section.marker_id == marker_id)
    }

    /// A name for the next new section, following a common song order.
    pub fn next_section_name(&self) -> String {
        let count = self.markers.len();
        SECTION_NAMES.get(count).map_or_else(
            || format!("Section {}", count + 1),
            |name| (*name).to_owned(),
        )
    }

    /// Starts a section named `name` at `tick` and returns its marker id.
    pub fn add_section(&mut self, tick: u64, name: &str) -> u64 {
        let id = self.add_marker(tick);
        self.rename_marker(id, name);
        id
    }

    /// Where a new section should start: the end of the last section, or
    /// the start of the song when there are none.
    pub fn next_section_start(&self) -> u64 {
        self.sections().last().map_or(0, |section| section.end_tick)
    }

    /// Repeats a section right after itself, with everything in it (clips,
    /// automation, tempo and marker), pushing later music back.
    pub fn duplicate_section(&mut self, marker_id: u64) -> bool {
        let Some(section) = self.section(marker_id) else {
            return false;
        };
        self.duplicate_time(section.start_tick, section.end_tick)
    }

    /// Copy directly to an original boundary on a draft so a refused edit
    /// leaves no extra bars.
    pub fn copy_section_to(&mut self, marker_id: u64, before: u64) -> Result<u64, &'static str> {
        let section = self
            .section(marker_id)
            .ok_or("That section no longer exists")?;
        let (start, end) = (section.start_tick, section.end_tick);
        if (start..end).contains(&before) && before != start {
            return Err("Choose a section boundary");
        }
        before
            .checked_add(section.length_ticks())
            .ok_or("Song too long")?;
        let mut draft = self.clone();
        if !draft.copy_time_to(start, end, before) {
            return Err("This section would expand a loop beyond the project limit");
        }
        let id = draft
            .markers
            .iter()
            .rev()
            .find(|m| m.tick == before)
            .ok_or("Could not copy the section marker")?
            .id;
        *self = draft;
        Ok(id)
    }

    /// Removes a section and its bars; later music moves earlier to close the gap.
    pub fn delete_section(&mut self, marker_id: u64) -> bool {
        let Some(section) = self.section(marker_id) else {
            return false;
        };
        self.delete_time(section.start_tick, section.end_tick)
    }

    /// Moves a section so it starts at `before` (another section's start or
    /// the end of the last section), swapping it with the music in between.
    pub fn move_section_to(&mut self, marker_id: u64, before: u64) -> Result<(), &'static str> {
        let section = self
            .section(marker_id)
            .ok_or("That section no longer exists")?;
        self.move_section(section.start_tick, section.end_tick, before)
    }

    /// Swaps a section with its neighbour (`later`: the next one, else the previous).
    pub fn swap_section(&mut self, marker_id: u64, later: bool) -> Result<(), &'static str> {
        let sections = self.sections();
        let index = sections
            .iter()
            .position(|section| section.marker_id == marker_id)
            .ok_or("That section no longer exists")?;
        let before = if later {
            sections
                .get(index + 1)
                .map(|next| next.end_tick)
                .ok_or("This is already the last section")?
        } else {
            index
                .checked_sub(1)
                .map(|previous| sections[previous].start_tick)
                .ok_or("This is already the first section")?
        };
        self.move_section(sections[index].start_tick, sections[index].end_tick, before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> (Project, u64) {
        let mut project = Project::demo_4bar();
        let bar = project.signature_map().shift_bars(0, 1);
        project.markers.clear();
        // Lead fills bars 1–4; sections Intro (1–2), Verse (3–4).
        project.add_section(0, "Intro");
        project.add_section(2 * bar, "Verse");
        (project, bar)
    }

    #[test]
    fn a_marker_at_the_end_of_time_never_makes_a_backwards_section() {
        for tick in [u64::MAX, u64::MAX - 1] {
            let (mut project, _) = song();
            let far = project.add_section(tick, "Far");
            let section = project.section(far).unwrap();
            assert!(section.end_tick >= section.start_tick, "marker at {tick}");
            assert_eq!(
                section.length_ticks(),
                section.end_tick - section.start_tick
            );
            // Repeating it is a no-op rather than an overflow.
            assert!(project.duplicate_section(far));
            // Copying it after itself must not overflow either (refusing is fine).
            let _ = project.copy_section_to(far, section.end_tick);
        }
    }

    #[test]
    fn sections_run_from_marker_to_marker_and_the_last_to_the_song_end() {
        let (project, bar) = song();
        let sections = project.sections();
        let spans: Vec<_> = sections
            .iter()
            .map(|s| (s.name.as_str(), s.start_tick / bar, s.end_tick / bar))
            .collect();
        assert_eq!(spans, [("Intro", 0, 2), ("Verse", 2, 4)]);
        assert_eq!(project.next_section_start(), 4 * bar);
        assert_eq!(project.next_section_name(), "Chorus");
    }

    #[test]
    fn a_marker_past_the_music_still_makes_a_one_bar_section() {
        let (mut project, bar) = song();
        project.add_section(10 * bar, "Outro");
        let last = project.sections().pop().unwrap();
        assert_eq!((last.start_tick / bar, last.end_tick / bar), (10, 11));
    }

    #[test]
    fn duplicate_and_delete_carry_the_section_and_its_music() {
        let (mut project, bar) = song();
        let verse = project.sections()[1].marker_id;
        let notes_before = project.tracks[0]
            .clips
            .iter()
            .map(|c| c.notes.len())
            .sum::<usize>();
        assert!(project.duplicate_section(verse));
        let names: Vec<_> = project.sections().iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["Intro", "Verse", "Verse"]);
        assert_eq!(project.content_end_tick(), 6 * bar);
        let notes_after = project.tracks[0]
            .clips
            .iter()
            .map(|c| c.notes.len())
            .sum::<usize>();
        assert!(notes_after > notes_before, "the copy has the verse's notes");

        let intro = project.sections()[0].marker_id;
        assert!(project.delete_section(intro));
        let spans: Vec<_> = project
            .sections()
            .iter()
            .map(|s| (s.name.clone(), s.start_tick / bar))
            .collect();
        assert_eq!(spans, [("Verse".to_owned(), 0), ("Verse".to_owned(), 2)]);
        assert_eq!(project.content_end_tick(), 4 * bar);
    }

    #[test]
    fn copying_a_pickup_preserves_the_next_sections_downbeat() {
        let mut p = Project::default();
        let sig = p.transport.time_signature;
        p.signature_points.push(crate::SignaturePoint {
            tick: 480,
            signature: sig,
        });
        let pickup = p.add_section(0, "Pickup");
        p.add_section(480, "Rain");
        let chorus = p.add_section(8160, "Chorus");
        let copy = p.copy_section_to(pickup, 8160).unwrap();
        let after = p.signature_map();
        assert_eq!(p.section(copy).unwrap().start_tick, 8160);
        assert_eq!(p.section(chorus).unwrap().start_tick, 8640);
        assert_eq!(after.bar_tick(4), 8640); // now bar 5, not half a beat after bar 4
        assert_eq!(after.bar_tick(5), 12480);
        // A duplicate of the pickup at the start must also preserve two short bars.
        let mut short = Project::default();
        short.signature_points.push(crate::SignaturePoint {
            tick: 480,
            signature: sig,
        });
        let pickup = short.add_section(0, "Pickup");
        short.add_section(480, "Rain");
        assert!(short.duplicate_section(pickup));
        assert_eq!(short.signature_map().bar_tick(1), 480);
        assert_eq!(short.signature_map().bar_tick(2), 960);
    }

    #[test]
    fn copying_between_offbeat_markers_keeps_both_next_downbeats() {
        let mut p = Project::default();
        // The source crosses tick 3840, while music resuming at 9000 used
        // to hit its next bar at 11520. Neither splice is on a downbeat.
        let a = p.add_section(1000, "A");
        p.add_section(5000, "B");
        p.add_section(9000, "C");
        p.copy_section_to(a, 9000).unwrap();
        let grid = p.signature_map();
        let copied_downbeat = 9000 + (3840 - 1000);
        let resumed_downbeat = 11520 + (5000 - 1000);
        for tick in [copied_downbeat, resumed_downbeat] {
            assert_eq!(grid.floor(tick, GridDivision::Bar), tick);
        }
    }

    #[test]
    fn copying_a_regular_section_keeps_the_regular_grid_and_no_meter_points() {
        let mut p = Project::default();
        let a = p.add_section(0, "A");
        p.add_section(3840, "B");
        assert!(p.duplicate_section(a));
        assert!(p.signature_points.is_empty());
        assert_eq!(p.signature_map().bar_tick(3), 11520);
    }

    #[test]
    fn copying_to_another_boundary_preserves_the_original_and_returns_a_new_marker() {
        let (mut project, bar) = song();
        let intro = project.sections()[0].marker_id;
        let copy = project.copy_section_to(intro, 4 * bar).unwrap();
        assert_ne!(copy, intro);
        assert_eq!(project.section(copy).unwrap().start_tick, 4 * bar);
        assert_eq!(project.section(intro).unwrap().start_tick, 0);
        assert_eq!(project.content_end_tick(), 6 * bar);

        let verse = project.sections()[1].marker_id;
        let first = project.copy_section_to(verse, 0).unwrap();
        assert_eq!(project.section(first).unwrap().start_tick, 0);
        assert_eq!(project.section(verse).unwrap().start_tick, 4 * bar);
        assert_eq!(project.content_end_tick(), 8 * bar);
        let before = project.clone();
        assert!(project.copy_section_to(verse, 5 * bar).is_err());
        assert_eq!(project, before);
    }

    #[test]
    fn moving_a_section_swaps_it_with_the_music_in_between() {
        let (mut project, bar) = song();
        let first_note = |p: &Project, from: u64, to: u64| {
            p.tracks[0]
                .clips
                .iter()
                .flat_map(|c| {
                    c.notes
                        .iter()
                        .map(move |n| (c.start_tick + n.start_tick, n.pitch))
                })
                .filter(|(at, _)| (from..to).contains(at))
                .min()
                .map(|(_, pitch)| pitch)
        };
        let verse_pitch = first_note(&project, 2 * bar, 4 * bar);
        let verse = project.sections()[1].marker_id;
        project.move_section_to(verse, 0).unwrap();
        let names: Vec<_> = project.sections().iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["Verse", "Intro"]);
        assert_eq!(first_note(&project, 0, 2 * bar), verse_pitch);
        assert_eq!(
            project.sections()[0].marker_id,
            verse,
            "the marker moved with it"
        );

        project.swap_section(verse, true).unwrap();
        let names: Vec<_> = project.sections().iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["Intro", "Verse"]);
        assert!(project.swap_section(verse, true).is_err(), "already last");
    }
}
