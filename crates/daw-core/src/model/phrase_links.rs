//! Linked phrases: MIDI and step clips that share what they play.
//!
//! Every linked clip stays an ordinary clip with its own notes, so playback,
//! export and earlier versions of the app need no knowledge of links. A
//! [`PhraseLink`] only names the clips that belong together;
//! [`Project::follow_linked_phrases`] keeps them alike after each edit.
//!
//! What belongs to the phrase: notes, controllers, takes and step patterns.
//! What belongs to one copy: position, track, length, looping, mute, color
//! and name. "Linked" microphones on audio tracks are a separate feature
//! (see `edit_linked_audio`).

use super::*;
use std::collections::HashMap;

/// Clips that play the same phrase. A link may be down to its last clip: a
/// cut copy can still be pasted back into it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhraseLink {
    pub id: u64,
    pub clips: Vec<u64>,
}

/// Why an edit made a linked copy independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unlinked {
    /// It was split, joined, trimmed at the front or taken out by hand.
    Own,
    /// One edit changed several copies in different ways.
    Differs,
    /// It sits on another track that is frozen, so it cannot change.
    Frozen,
}

/// What an edit did to linked phrases beyond the clip that was edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhraseNews {
    /// Copies that took over the edit.
    pub followed: Vec<u64>,
    /// Copies that became independent: clip, name and reason.
    pub unlinked: Vec<(u64, String, Unlinked)>,
    /// Copies still linked in the phrases those left.
    pub still_linked: usize,
    /// Copies with no room to grow with the phrase; they stop early.
    pub cramped: Vec<u64>,
}

impl PhraseNews {
    /// Adds what a later edit did.
    pub fn merge(&mut self, other: Self) {
        self.followed.extend(other.followed);
        if !other.unlinked.is_empty() {
            self.still_linked = other.still_linked;
        }
        self.unlinked.extend(other.unlinked);
        self.cramped.extend(other.cramped);
    }

    /// What the user should be told. Copies that simply followed are not
    /// news: that is what linking is for.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        let mut parts = Vec::new();
        let mut reasons: Vec<_> = self.unlinked.iter().map(|(.., why)| *why).collect();
        reasons.sort_unstable();
        reasons.dedup();
        for why in reasons {
            let names: Vec<_> = self
                .unlinked
                .iter()
                .filter(|entry| entry.2 == why)
                .map(|entry| entry.1.as_str())
                .collect();
            let (who, verb) = match names[..] {
                [name] => (format!("“{name}”"), "is"),
                _ => (format!("{} linked clips", names.len()), "are"),
            };
            parts.push(match why {
                Unlinked::Own => format!("{who} {verb} independent now"),
                Unlinked::Differs => {
                    format!("{who} changed differently and {verb} independent now")
                }
                Unlinked::Frozen => {
                    format!("{who} {verb} on a frozen track and independent now")
                }
            });
        }
        if !parts.is_empty() && self.still_linked > 1 {
            parts.push(format!("{} others stay linked", self.still_linked));
        }
        match self.cramped.len() {
            0 => {}
            1 => parts.push("1 linked copy has no room to grow, so it stops early".into()),
            n => parts.push(format!(
                "{n} linked copies have no room to grow, so they stop early"
            )),
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// The part of a clip that its loop and right edge show.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    looped: bool,
    cycle: Option<u64>,
    length: u64,
}

impl Clip {
    fn window(&self) -> Window {
        Window {
            looped: self.looped,
            cycle: self.loop_length_ticks,
            length: self.length_ticks,
        }
    }

    /// Whether both clips hold the same phrase, whatever its event IDs are and
    /// however much of it each clip shows. The clip's own notes are
    /// authoritative for the active take, whose stored copy may be older.
    #[must_use]
    pub fn same_phrase(&self, other: &Self) -> bool {
        fn notes(a: &[MidiNote], b: &[MidiNote]) -> bool {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| *a == MidiNote { id: a.id, ..*b })
        }
        fn points(a: &[MidiControlPoint], b: &[MidiControlPoint]) -> bool {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| *a == MidiControlPoint { id: a.id, ..*b })
        }
        let takes = |a: &[MidiTake], b: &[MidiTake]| {
            a.len() == b.len()
                && a.iter().zip(b).enumerate().all(|(i, (a, b))| {
                    a.name == b.name
                        && (i == self.active_take
                            || (notes(&a.notes, &b.notes)
                                && points(&a.control_events, &b.control_events)))
                })
        };
        self.offset_ticks == other.offset_ticks
            && self.active_take == other.active_take
            && self.pattern == other.pattern
            && self.trim_chase_ids.len() == other.trim_chase_ids.len()
            && notes(&self.notes, &other.notes)
            && notes(&self.trimmed_notes, &other.trimmed_notes)
            && points(&self.control_events, &other.control_events)
            && points(&self.trimmed_control_events, &other.trimmed_control_events)
            && takes(&self.takes, &other.takes)
            && takes(&self.trimmed_takes, &other.trimmed_takes)
    }

    /// Event IDs in an order that is the same for every copy of a phrase.
    fn phrase_ids(&self) -> impl Iterator<Item = u64> {
        let inactive = |takes: &[MidiTake]| {
            takes
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != self.active_take)
                .flat_map(|(_, take)| {
                    let notes = take.notes.iter().map(|n| n.id);
                    notes.chain(take.control_events.iter().map(|p| p.id))
                })
                .collect::<Vec<_>>()
        };
        self.notes
            .iter()
            .chain(&self.trimmed_notes)
            .map(|n| n.id)
            .chain(
                self.control_events
                    .iter()
                    .chain(&self.trimmed_control_events)
                    .map(|p| p.id),
            )
            .chain(inactive(&self.takes))
            .chain(inactive(&self.trimmed_takes))
    }

    /// Whether going from `old` to this clip rewrote its steps, which decide
    /// how long the phrase is.
    fn steps_edited(&self, old: &Self) -> bool {
        self.pattern != old.pattern && self.pattern_in_sync()
    }

    /// Whether an edit from `old` cut this clip up instead of changing its
    /// phrase: split, front trim, unrolled loop, bars removed. Its notes no
    /// longer mean the same thing in the other copies.
    fn recut_from(&self, old: &Self) -> bool {
        if self.steps_edited(old) {
            return false;
        }
        // Half and double speed scale a loop together with its cycle.
        let rescaled =
            self.looped && old.looped && self.loop_cycle_ticks() != old.loop_cycle_ticks();
        self.offset_ticks != old.offset_ticks
            || self.looped != old.looped
            || (self.length_ticks < old.length_ticks && !rescaled)
    }
}

/// Where a linked clip is: its track and its index there.
type Places = HashMap<u64, (usize, usize)>;

impl Project {
    pub(super) fn no_phrase_links(links: &Shared<Vec<PhraseLink>>) -> bool {
        links.is_empty()
    }

    fn link_of(&self, clip: u64) -> Option<&PhraseLink> {
        self.phrase_links.iter().find(|l| l.clips.contains(&clip))
    }

    /// Every clip linked with `clip`, itself included. Empty when the clip is
    /// independent.
    #[must_use]
    pub fn linked_copies(&self, clip: u64) -> &[u64] {
        self.link_of(clip)
            .filter(|l| l.clips.len() > 1)
            .map_or(&[], |l| &l.clips)
    }

    /// The link a copied clip can be pasted back into.
    #[must_use]
    pub fn phrase_of(&self, clip: u64) -> Option<u64> {
        self.link_of(clip)
            .filter(|l| l.clips.len() > 1)
            .map(|l| l.id)
    }

    fn phrase_places(&self, ids: &HashSet<u64>) -> Places {
        let mut places = Places::new();
        for (row, track) in self.tracks.iter().enumerate() {
            for (at, clip) in track.clips.iter().enumerate() {
                if ids.contains(&clip.id) {
                    places.insert(clip.id, (row, at));
                }
            }
        }
        places
    }

    fn clip_at(&self, (row, at): (usize, usize)) -> &Clip {
        &self.tracks[row].clips[at]
    }

    /// Links clips that already hold the same phrase, together with every
    /// clip they were linked with. Returns how many clips now belong to it.
    pub fn link_phrases(&mut self, clips: &[u64]) -> Result<usize, &'static str> {
        let wanted: HashSet<u64> = clips.iter().copied().collect();
        if wanted.len() < 2 {
            return Err("Select two or more MIDI clips to link");
        }
        let places = self.phrase_places(&wanted);
        if places.len() != wanted.len() {
            return Err("Only MIDI and step clips can be linked");
        }
        let first = self.clip_at(places[&clips[0]]);
        if !places
            .values()
            .all(|&at| self.clip_at(at).same_phrase(first))
        {
            return Err("These clips play different notes. Linked clips start as copies");
        }
        let mut id = None;
        let mut members = Vec::new();
        self.phrase_links.retain(|link| {
            let joins = link.clips.iter().any(|c| wanted.contains(c));
            if joins {
                id.get_or_insert(link.id);
                members.extend(&link.clips);
            }
            !joins
        });
        for &clip in clips {
            if !members.contains(&clip) {
                members.push(clip);
            }
        }
        let count = members.len();
        let id = id.unwrap_or_else(|| self.new_phrase_id());
        self.phrase_links.push(PhraseLink { id, clips: members });
        Ok(count)
    }

    fn new_phrase_id(&mut self) -> u64 {
        loop {
            let id = self.allocate_id();
            if self.phrase_links.iter().all(|l| l.id != id) {
                return id;
            }
        }
    }

    /// Keeps a fresh copy of a linked clip in its phrase. Does nothing for a
    /// copy of an independent clip, or one that holds only part of it.
    pub fn link_copy(&mut self, source: u64, copy: u64) -> bool {
        self.phrase_of(source)
            .is_some_and(|phrase| self.rejoin_phrase(phrase, copy))
    }

    /// Puts a pasted clip back into the phrase it was copied from, unless the
    /// phrase has changed since. When all its clips were cut, the pasted ones
    /// carry the phrase on.
    pub fn rejoin_phrase(&mut self, phrase: u64, clip: u64) -> bool {
        if self.link_of(clip).is_some() {
            return false;
        }
        let Some(index) = self.phrase_links.iter().position(|l| l.id == phrase) else {
            self.phrase_links.push(PhraseLink {
                id: phrase,
                clips: vec![clip],
            });
            return true;
        };
        let mut ids: HashSet<u64> = self.phrase_links[index].clips.iter().copied().collect();
        ids.insert(clip);
        let places = self.phrase_places(&ids);
        let Some(&new) = places.get(&clip) else {
            return false;
        };
        // Clips cut in this same edit are still listed until it is committed,
        // and one that this edit changed has not reached the others yet.
        let pasted = self.clip_at(new);
        if !places
            .values()
            .all(|&at| self.clip_at(at).same_phrase(pasted))
        {
            return false;
        }
        self.phrase_links[index].clips.push(clip);
        true
    }

    /// Takes one clip out of its phrase. It keeps its notes, and the other
    /// copies stay linked.
    pub fn make_independent(&mut self, clip: u64) -> bool {
        let Some(index) = self
            .phrase_links
            .iter()
            .position(|l| l.clips.contains(&clip))
        else {
            return false;
        };
        let clips = &mut self.phrase_links[index].clips;
        clips.retain(|&id| id != clip);
        if clips.is_empty() {
            self.phrase_links.remove(index);
        }
        true
    }

    /// Links the clips of a duplicated track with each other as their
    /// originals are, but not with the originals: the new track is usually
    /// there to be played differently. Returns the new link for each old one.
    pub(super) fn mirror_phrase_links(&mut self, copies: &[(u64, u64)]) -> HashMap<u64, u64> {
        if self.phrase_links.is_empty() {
            return HashMap::new();
        }
        let copies: HashMap<u64, u64> = copies.iter().copied().collect();
        let sets: Vec<(u64, Vec<u64>)> = self
            .phrase_links
            .iter()
            .map(|l| {
                let clips = l.clips.iter().filter_map(|c| copies.get(c)).copied();
                (l.id, clips.collect())
            })
            .filter(|(_, set): &(u64, Vec<u64>)| set.len() > 1)
            .collect();
        let mut links = HashMap::new();
        for (old, clips) in sets {
            let id = self.new_phrase_id();
            links.insert(old, id);
            self.phrase_links.push(PhraseLink { id, clips });
        }
        links
    }

    /// After an edit from `before`, carries a change to one copy of a phrase
    /// over to its other copies. A copy the edit cut up, or changed in another
    /// way than the rest, becomes independent; the rest stay linked. Running
    /// it again on the result changes nothing.
    pub fn follow_linked_phrases(&mut self, before: &Self) -> PhraseNews {
        let mut news = PhraseNews::default();
        let same_tracks = self.tracks.len() == before.tracks.len()
            && self
                .tracks
                .iter()
                .zip(&before.tracks)
                .all(|(a, b)| Shared::ptr_eq(a, b));
        if self.phrase_links.is_empty() && before.phrase_links.is_empty()
            || same_tracks && self.phrase_links == before.phrase_links
        {
            return news;
        }
        let ids: HashSet<u64> = self
            .phrase_links
            .iter()
            .chain(before.phrase_links.iter())
            .flat_map(|l| l.clips.iter().copied())
            .collect();
        let now = self.phrase_places(&ids);
        let was = before.phrase_places(&ids);
        let mut left = HashSet::new();
        // Joining clips takes the kept one out of its phrase on its own.
        for &clip in before
            .phrase_links
            .iter()
            .filter(|l| l.clips.len() > 1)
            .flat_map(|l| &l.clips)
        {
            if let Some(&at) = now.get(&clip)
                && self.link_of(clip).is_none()
            {
                news.unlinked
                    .push((clip, self.clip_at(at).name.clone(), Unlinked::Own));
                left.extend(before.link_of(clip).map(|l| l.id));
            }
        }
        for index in 0..self.phrase_links.len() {
            if self.follow_phrase(index, before, &now, &was, &mut news) {
                left.insert(self.phrase_links[index].id);
            }
        }
        news.still_linked = self
            .phrase_links
            .iter()
            .filter(|l| left.contains(&l.id) && l.clips.len() > 1)
            .map(|l| l.clips.len())
            .sum();
        if self.phrase_links.iter().any(|l| l.clips.is_empty()) {
            self.phrase_links.retain(|l| !l.clips.is_empty());
        }
        news
    }

    /// [`Self::follow_linked_phrases`] for one phrase. Returns whether a copy
    /// had to leave it.
    fn follow_phrase(
        &mut self,
        index: usize,
        before: &Self,
        now: &Places,
        was: &Places,
        news: &mut PhraseNews,
    ) -> bool {
        let listed = &self.phrase_links[index].clips;
        let mut members: Vec<u64> = listed
            .iter()
            .copied()
            .filter(|c| now.contains_key(c))
            .collect();
        if members.len() != listed.len() {
            self.phrase_links[index].clips.clone_from(&members);
        }
        let alike = |p: &Self, ids: &[u64]| {
            ids.windows(2).all(|pair| {
                p.clip_at(now[&pair[0]])
                    .same_phrase(p.clip_at(now[&pair[1]]))
            })
        };
        if alike(self, &members) {
            return false;
        }
        members.sort_by_key(|c| (self.clip_at(now[c]).start_tick, *c));
        let old = |clip: u64| was.get(&clip).map(|&at| before.clip_at(at));
        // Copies this edit changed, grouped by what they play now. New copies
        // never lead: they were made from the phrase, not edited in it.
        let mut versions: Vec<Vec<u64>> = Vec::new();
        let mut leaving: Vec<(u64, Unlinked)> = Vec::new();
        let mut waiting = Vec::new();
        for &clip in &members {
            let current = self.clip_at(now[&clip]);
            match old(clip) {
                Some(previous) if !current.same_phrase(previous) => {
                    if current.recut_from(previous) {
                        leaving.push((clip, Unlinked::Own));
                    } else if let Some(version) = versions
                        .iter_mut()
                        .find(|v| self.clip_at(now[&v[0]]).same_phrase(current))
                    {
                        version.push(clip);
                    } else {
                        versions.push(vec![clip]);
                    }
                }
                _ => waiting.push(clip),
            }
        }
        // The version most copies agree on leads; the earliest breaks a tie.
        let most = versions.iter().map(Vec::len).max().unwrap_or(0);
        let lead = versions.iter().position(|v| v.len() == most);
        for (i, version) in versions.iter().enumerate() {
            if Some(i) != lead {
                leaving.extend(version.iter().map(|&c| (c, Unlinked::Differs)));
            }
        }
        if let Some(lead) = lead.map(|i| versions[i][0]) {
            let source = self.clip_at(now[&lead]).clone();
            let previous = old(lead).expect("only clips from before the edit lead");
            for clip in waiting {
                let place = now[&clip];
                let row = &self.tracks[place.0];
                let current = self.clip_at(place);
                if current.same_phrase(&source) {
                    continue;
                }
                if !current.same_phrase(previous) {
                    leaving.push((clip, Unlinked::Differs));
                } else if row.is_frozen() && place.0 != now[&lead].0 {
                    leaving.push((clip, Unlinked::Frozen));
                } else {
                    if !self.take_over_phrase(place, &source, previous) {
                        news.cramped.push(clip);
                    }
                    news.followed.push(clip);
                }
            }
        } else if let Some(&first) = waiting.first() {
            // Only a copy made in this edit can differ here.
            let kept = waiting
                .iter()
                .copied()
                .find(|&c| old(c).is_some())
                .unwrap_or(first);
            let kept = self.clip_at(now[&kept]);
            leaving.extend(
                waiting
                    .iter()
                    .filter(|c| !self.clip_at(now[c]).same_phrase(kept))
                    .map(|&c| (c, Unlinked::Own)),
            );
        }
        if leaving.is_empty() {
            return false;
        }
        let clips = &mut self.phrase_links[index].clips;
        clips.retain(|c| leaving.iter().all(|(gone, _)| gone != c));
        for (clip, why) in leaving {
            let name = self.clip_at(now[&clip]).name.clone();
            news.unlinked.push((clip, name, why));
        }
        true
    }

    /// Gives the clip at `place` the phrase of `source`, which was `previous`
    /// before the edit. Events that already existed keep the IDs they have in
    /// this copy. Returns `false` if the phrase grew and the copy could not.
    pub(super) fn take_over_phrase(
        &mut self,
        place: (usize, usize),
        source: &Clip,
        previous: &Clip,
    ) -> bool {
        let target = self.clip_at(place);
        let known: HashMap<u64, u64> = previous.phrase_ids().zip(target.phrase_ids()).collect();
        let mut next_id = self.next_id.max(1);
        let mut phrase = source.clone();
        phrase.remap_event_ids(|id| {
            known.get(&id).copied().unwrap_or_else(|| {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                id
            })
        });
        self.next_id = next_id;

        let (old, new) = (previous.window(), source.window());
        let shown = self.clip_at(place).window();
        let steps = source.steps_edited(previous);
        let mut window = shown;
        // A loop repeats the phrase, so its cycle belongs to the phrase.
        if let (true, Some(pattern)) = (steps, &source.pattern) {
            window.cycle = shown.looped.then(|| pattern.duration());
        } else if shown.looped && old.looped && new.looped && shown.cycle == old.cycle {
            window.cycle = new.cycle;
        }
        let mut fits = true;
        // A copy that showed the whole phrase keeps doing so.
        if shown == old && new.looped == old.looped && new.length != old.length {
            let track = &self.tracks[place.0];
            let start = track.clips[place.1].start_tick;
            let (from, to) = (
                start.saturating_add(shown.length),
                start.saturating_add(new.length),
            );
            fits = !track
                .clips
                .iter()
                .any(|c| (from..to).contains(&c.start_tick));
            if fits {
                window.length = new.length;
            }
        }
        if window.looped {
            let cycle = window.cycle.unwrap_or(window.length).max(1);
            window.length = window
                .length
                .min(cycle.saturating_mul(crate::MAX_LOOP_ITERATIONS_PER_CLIP));
        }

        let clip = &mut self.tracks[place.0].clips[place.1];
        clip.pattern = phrase.pattern;
        clip.notes = phrase.notes;
        clip.trimmed_notes = phrase.trimmed_notes;
        clip.trimmed_control_events = phrase.trimmed_control_events;
        clip.trim_chase_ids = phrase.trim_chase_ids;
        clip.trimmed_takes = phrase.trimmed_takes;
        clip.control_events = phrase.control_events;
        // A clip without takes keeps saying where it comes from itself.
        if !(clip.takes.is_empty() && phrase.takes.is_empty()) {
            clip.sources = phrase.sources;
        }
        clip.takes = phrase.takes;
        clip.active_take = phrase.active_take;
        clip.loop_length_ticks = window.cycle;
        clip.length_ticks = window.length;
        fits
    }

    /// Checks links from a file. A clip that is missing or no longer matches
    /// leaves its phrase and the others stay linked. Returns how many clips
    /// that exist had to leave.
    pub(super) fn repair_phrase_links(&mut self) -> usize {
        if self.phrase_links.is_empty() {
            return 0;
        }
        let ids: HashSet<u64> = self
            .phrase_links
            .iter()
            .flat_map(|l| l.clips.iter().copied())
            .collect();
        let places = self.phrase_places(&ids);
        let mut links = std::mem::take(&mut *self.phrase_links);
        let (mut seen, mut phrases) = (HashSet::new(), HashSet::new());
        let mut left = 0;
        links.retain_mut(|link| {
            link.clips
                .retain(|c| places.contains_key(c) && seen.insert(*c));
            let mut versions: Vec<Vec<u64>> = Vec::new();
            for &clip in &link.clips {
                let current = self.clip_at(places[&clip]);
                match versions
                    .iter_mut()
                    .find(|v| self.clip_at(places[&v[0]]).same_phrase(current))
                {
                    Some(version) => version.push(clip),
                    None => versions.push(vec![clip]),
                }
            }
            let found = link.clips.len();
            versions.sort_by_key(|v| std::cmp::Reverse(v.len()));
            link.clips = versions.into_iter().next().unwrap_or_default();
            if link.clips.len() < 2 {
                left += if found > 1 { found } else { 0 };
                return false;
            }
            left += found - link.clips.len();
            true
        });
        for link in &mut links {
            if link.id == 0 || !phrases.insert(link.id) {
                link.id = self.allocate_id();
                phrases.insert(link.id);
            }
            self.next_id = self.next_id.max(link.id.saturating_add(1));
        }
        self.phrase_links = links.into();
        left
    }
}

#[cfg(test)]
mod tests;
