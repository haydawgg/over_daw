//! UI-side, bounded retrospective MIDI memory; nothing here runs in the audio callback.

use std::{collections::VecDeque, sync::Arc};

use daw_core::{LiveMidiEvent, LoopRegion, TempoMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Domain {
    Stopped,
    Playing {
        seek: u64,
        cue: u64,
        cycle: Option<LoopRegion>,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Position {
    pub domain: Domain,
    pub song: Option<u64>,
    pub linear: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct RetroEvent {
    pub(crate) event: LiveMidiEvent,
    pub(crate) at_ns: u64,
    pub(crate) song_tick: Option<u64>,
    pub(crate) channel: Option<u8>,
    pub(super) port: Option<u8>,
    // None means no track was listening. A hardware event that fails an
    // explicitly armed track's input filter is not an unassigned performance.
    pub(super) targets: Option<Arc<[u64]>>,
    pub(super) linear: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct RetrospectiveMidiBuffer {
    events: VecDeque<RetroEvent>,
    domain: Option<Domain>,
    note_ons: usize,
    routed_ons: usize,
    pub(super) route_scratch: Vec<u64>,
}

const MAX_EVENTS: usize = 4_096;
const MAX_AGE_NS: u64 = 60_000_000_000;
const PHRASE_GAP_NS: u64 = 4_000_000_000;

impl RetroEvent {
    fn playable_onset(&self) -> bool {
        matches!(self.event, LiveMidiEvent::NoteOn { .. })
            && self.targets.as_ref().is_none_or(|ids| !ids.is_empty())
    }
    fn routed_onset(&self) -> bool {
        self.playable_onset() && self.targets.is_some()
    }
}

impl RetrospectiveMidiBuffer {
    pub(super) fn share_routes(&self, ids: &[u64]) -> Arc<[u64]> {
        self.events
            .back()
            .and_then(|e| e.targets.as_ref())
            .filter(|last| last.as_ref() == ids)
            .map_or_else(|| Arc::from(ids), Arc::clone)
    }

    pub(super) fn remember(&mut self, mut e: RetroEvent, pos: Position, tempo: &TempoMap) {
        let changed = self.domain.is_some_and(|d| d != pos.domain);
        if !e.playable_onset() && matches!(e.event, LiveMidiEvent::NoteOn { .. }) {
            return;
        }
        if changed && !e.playable_onset() {
            // A release just after Stop (or a seek) still closes the held
            // performance, not a one-tick note at the new cursor.
            if let Some(prev) = self.events.back() {
                e.song_tick = prev.song_tick.map(|t| {
                    let secs = e.at_ns.saturating_sub(prev.at_ns) as f64 / 1e9;
                    tempo.seconds_to_tick(tempo.tick_to_seconds(t) + secs)
                });
                e.linear = prev
                    .linear
                    .zip(e.song_tick.zip(prev.song_tick))
                    .map(|(base, (now, prev))| base.saturating_add(now.saturating_sub(prev)));
            }
        } else {
            if changed {
                self.clear();
            }
            self.domain = Some(pos.domain);
            e.song_tick = pos.song;
            e.linear = pos.linear;
        }
        while self
            .events
            .front()
            .is_some_and(|f| e.at_ns.saturating_sub(f.at_ns) > MAX_AGE_NS)
            || self.events.len() >= MAX_EVENTS
        {
            if let Some(old) = self.events.pop_front() {
                self.note_ons -= usize::from(old.playable_onset());
                self.routed_ons -= usize::from(old.routed_onset());
            }
        }
        self.note_ons += usize::from(e.playable_onset());
        self.routed_ons += usize::from(e.routed_onset());
        self.events.push_back(e);
    }

    #[cfg(test)]
    pub(crate) fn push(
        &mut self,
        event: LiveMidiEvent,
        channel: Option<u8>,
        at_ns: u64,
        song_tick: Option<u64>,
    ) {
        let domain = if song_tick.is_some() {
            Domain::Playing {
                seek: 0,
                cue: 0,
                cycle: None,
            }
        } else {
            Domain::Stopped
        };
        self.remember(
            RetroEvent {
                event,
                channel,
                at_ns,
                song_tick,
                port: None,
                targets: None,
                linear: song_tick,
            },
            Position {
                domain,
                song: song_tick,
                linear: song_tick,
            },
            &TempoMap::new(120., &[]),
        );
    }

    pub(crate) fn has_notes(&self) -> bool {
        self.note_ons != 0
    }
    pub(crate) fn has_routed_notes(&self) -> bool {
        self.routed_ons != 0
    }
    pub(crate) fn clear(&mut self) {
        self.events.clear();
        self.domain = None;
        self.note_ons = 0;
        self.routed_ons = 0;
    }

    /// Place the first event at the real cursor where it happened; use the
    /// engine's unfolded clock only for distances. Previous loop iterations
    /// must never push a rescued clip hundreds of bars into the song.
    pub(crate) fn phrase(&self, ticks_per_bar: u64) -> Vec<RetroEvent> {
        let Some(last) = self.events.back() else {
            return Vec::new();
        };
        let floor = last
            .linear
            .map(|t| t.saturating_sub(ticks_per_bar.max(1).saturating_mul(8)));
        // A controller can lead a new phrase. Commit the split only once
        // a playable note follows, and never split across a held key.
        let mut first = 0;
        let mut candidate = 0;
        let mut held = std::collections::BTreeMap::new();
        let mut previous = 0;
        for (index, e) in self.events.iter().enumerate() {
            if held.is_empty() && e.at_ns.saturating_sub(previous) > PHRASE_GAP_NS {
                candidate = index;
            }
            previous = e.at_ns;
            let key = |pitch| (e.port, e.channel, pitch);
            match e.event {
                LiveMidiEvent::NoteOn { pitch, .. } => {
                    first = candidate;
                    *held.entry(key(pitch)).or_insert(0usize) += 1;
                }
                LiveMidiEvent::NoteOff { pitch } => {
                    if let Some(count) = held.get_mut(&key(pitch)) {
                        *count -= 1;
                        if *count == 0 {
                            held.remove(&key(pitch));
                        }
                    }
                }
                LiveMidiEvent::AllNotesOff => {
                    held.retain(|&(port, channel, _), _| (port, channel) != (e.port, e.channel));
                }
                _ => {}
            }
            if floor.zip(e.linear).is_some_and(|(floor, t)| t < floor) {
                first = index + 1;
                candidate = first;
            }
        }
        let base = self
            .events
            .get(first)
            .and_then(|e| e.song_tick.zip(e.linear));
        self.events
            .range(first..)
            .cloned()
            .map(|mut e| {
                if let Some(((song, linear), t)) = base.zip(e.linear) {
                    e.song_tick = Some(song.saturating_add(t.saturating_sub(linear)));
                }
                e
            })
            .collect()
    }
}
