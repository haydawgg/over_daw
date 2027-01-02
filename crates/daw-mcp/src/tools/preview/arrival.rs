//! What an instrument carries into protected bars. A controller stays where it
//! was last left, so a bend, pedal or sound change made in an earlier clip
//! still plays in bars that no edit touched. Compare what the protected notes
//! hear when they start, not which clips hold the messages: an idea may bend
//! as it likes before the bars, as long as it puts back what it changed.
use super::*;
use daw_core::{ControlEvent, MidiControlKind as K, NoteEvent, command::SequenceNoteIndex};
use std::collections::BTreeSet;

/// A pedal lifted just after the bar line, as pianists play it, only lengthens
/// the last chord's release. Ring that short is a tail, not a held note.
const PEDAL_TAIL: u64 = daw_core::PPQ as u64 / 4;

#[derive(Default)]
struct Part {
    controls: Vec<ControlEvent>,
    notes: Vec<(NoteEvent, u64)>,
}

fn parts(project: &Project) -> HashMap<u64, Part> {
    // The same events, in the same order, as playback and export.
    let sequence = project.compile_sequence();
    let mut parts: HashMap<u64, Part> = HashMap::new();
    for &event in &sequence.control_events {
        parts
            .entry(event.track_id)
            .or_default()
            .controls
            .push(event);
    }
    SequenceNoteIndex::new(&sequence).visit(0, u64::MAX, |note, end| {
        parts
            .entry(note.track_id)
            .or_default()
            .notes
            .push((note, end));
    });
    for part in parts.values_mut() {
        part.notes
            .sort_unstable_by_key(|(n, end)| (n.tick, n.pitch, n.velocity, n.channel, *end));
    }
    parts
}

/// How an instrument tells MIDI channels apart.
#[derive(Clone, Copy, PartialEq)]
enum Channels {
    /// It doesn't: every channel reaches the same voices.
    Together,
    /// Only the bend and its range are shared.
    OneBend,
    Apart,
    /// Apart, but this channel also shapes all the others.
    Mpe(u8),
}

/// One instrument and the tracks that play it.
struct Receiver {
    /// Each track with the channel its unaddressed events play on.
    tracks: Vec<(u64, u8)>,
    channels: Channels,
}

fn receivers(project: &Project, track: &Track) -> Vec<Receiver> {
    let zone = track.patch.mpe;
    let channels = match &track.clap_instrument {
        Some(plugin) if find_builtin_info(&plugin.plugin_id).is_some() => Channels::Together,
        Some(_) => Channels::Apart,
        None if zone.members > 0 => Channels::Mpe(zone.manager()),
        None => Channels::OneBend,
    };
    let default = match channels {
        Channels::Mpe(manager) => manager,
        _ => track.midi_output_channel.min(15),
    };
    let mut all = vec![Receiver {
        tracks: vec![(track.id, default)],
        channels,
    }];
    if track.midi_output_port.is_some() {
        // Tracks that share a port play the same hardware.
        all.push(Receiver {
            tracks: project
                .tracks
                .iter()
                .filter(|t| t.midi_output_port == track.midi_output_port)
                .map(|t| (t.id, t.midi_output_channel.min(15)))
                .collect(),
            channels: Channels::Apart,
        });
    }
    all
}

/// The value a controller has when nothing in the song has set it, for those
/// that have one: see Reset All Controllers in the MIDI specification.
fn neutral(kind: K) -> Option<i16> {
    match kind {
        K::ControlChange(1 | 64..=69) | K::PitchBend | K::ChannelPressure => Some(0),
        K::ControlChange(11) => Some(127),
        _ => None,
    }
}

fn is_data_entry(kind: K) -> bool {
    matches!(kind, K::ControlChange(6 | 38 | 96 | 97))
}

/// A registered (or not) parameter, such as the bend range, by its number.
type Parameter = (bool, Option<u8>, Option<u8>);

#[derive(Default, PartialEq)]
struct Parameters {
    selected: Option<Parameter>,
    /// Coarse and fine value, then later increments.
    values: BTreeMap<Parameter, (Option<i16>, Option<i16>, i32)>,
}

impl Parameters {
    fn read(&mut self, cc: u8, value: i16) {
        if let 98..=101 = cc {
            let private = cc < 100;
            let mut next = self
                .selected
                .filter(|s| s.0 == private)
                .unwrap_or((private, None, None));
            if cc % 2 == 1 {
                next.1 = u8::try_from(value).ok();
            } else {
                next.2 = u8::try_from(value).ok();
            }
            self.selected = Some(next);
            return;
        }
        let Some(number) = self
            .selected
            .filter(|s| s.1.is_some() && s.2.is_some() && (s.1, s.2) != (Some(127), Some(127)))
        else {
            return;
        };
        let entry = self.values.entry(number).or_default();
        match cc {
            6 => *entry = (Some(value), entry.1, 0),
            38 => *entry = (entry.0, Some(value), 0),
            96 => entry.2 += 1,
            _ => entry.2 -= 1,
        }
    }
    /// Drop what receivers assume anyway, so that stating it is no change.
    fn settle(&mut self, entry_follows: bool) {
        self.selected = self.selected.filter(|s| {
            entry_follows && s.1.is_some() && s.2.is_some() && (s.1, s.2) != (Some(127), Some(127))
        });
        self.values.retain(|number, value| {
            let usual = match number {
                (false, Some(0), Some(0)) => 2,
                (false, Some(0), Some(1 | 2)) => 64,
                _ => return true,
            };
            !matches!(value, (Some(v), None | Some(0), 0) if *v == usual)
        });
    }
}

/// What one channel's protected notes hear at their first moment.
#[derive(Default)]
struct State {
    /// That moment, or `None` when the bars are silent.
    at: Option<u64>,
    controls: BTreeMap<u16, (K, i16)>,
    /// The program, with the bank it was selected from.
    program: Option<([Option<i16>; 2], i16)>,
    /// A bank chosen for the next program change.
    bank: [Option<i16>; 2],
    parameters: Parameters,
    /// Key pressure on notes that were already sounding.
    keys: Vec<(u64, u8, i16)>,
    /// Released notes that the sustain pedal carries in.
    rung: Vec<(u64, u8, u8)>,
}

fn states(
    receiver: &Receiver,
    parts: &HashMap<u64, Part>,
    [start, end]: [u64; 2],
) -> BTreeMap<u8, State> {
    let channel = |raw: Option<u8>, default: u8| {
        if receiver.channels == Channels::Together {
            0
        } else {
            raw.unwrap_or(default).min(15)
        }
    };
    let played = || {
        receiver
            .tracks
            .iter()
            .filter_map(|(id, default)| Some((parts.get(id)?, *default)))
    };
    let mut controls: Vec<_> = played()
        .flat_map(|(part, default)| {
            part.controls
                .iter()
                .take_while(|e| e.tick < end)
                .map(move |e| (channel(e.channel, default), *e))
        })
        .collect();
    controls.sort_by_key(|(_, e)| (e.tick, matches!(e.kind, K::PolyPressure(_))));
    let notes: Vec<_> = played()
        .flat_map(|(part, default)| {
            part.notes
                .iter()
                .take_while(|(n, _)| n.tick < end)
                .map(move |(n, off)| (channel(n.channel, default), *n, *off))
        })
        .collect();

    let mut pedals: BTreeMap<u8, Vec<(u64, bool)>> = BTreeMap::new();
    for (ch, e) in &controls {
        if e.kind == K::ControlChange(64) {
            pedals.entry(*ch).or_default().push((e.tick, e.value >= 64));
        }
    }
    let rings = |ch: u8, off: u64| {
        let Some(pedal) = pedals.get(&ch) else {
            return false;
        };
        let after = pedal.partition_point(|(tick, _)| *tick <= off);
        after > 0
            && pedal[after - 1].1
            && pedal[after..]
                .iter()
                .find(|(_, down)| !down)
                .is_none_or(|(tick, _)| *tick > start.saturating_add(PEDAL_TAIL))
    };

    let mut out: BTreeMap<u8, State> = BTreeMap::new();
    for &(ch, note, off) in &notes {
        let rung = off <= start;
        if rung && !rings(ch, off) {
            continue;
        }
        let at = note.tick.max(start);
        let state = out.entry(ch).or_default();
        state.at = Some(state.at.map_or(at, |first| first.min(at)));
        if rung {
            state.rung.push((note.tick, note.pitch, note.velocity));
        }
        if note.tick < start
            && let Some((_, e)) = controls
                .iter()
                .take_while(|(_, e)| e.tick <= start)
                .filter(|(other, e)| {
                    *other == ch && e.tick >= note.tick && e.kind == K::PolyPressure(note.pitch)
                })
                .last()
            && e.value != 0
        {
            state.keys.push((note.tick, note.pitch, e.value));
        }
    }
    if let Channels::Mpe(manager) = receiver.channels
        && let Some(at) = out.values().filter_map(|state| state.at).min()
    {
        out.entry(manager).or_default().at = Some(at);
    }

    for (ch, state) in &mut out {
        let reaches = |other: u8, kind: K| {
            other == *ch
                || receiver.channels == Channels::OneBend
                    && matches!(kind, K::PitchBend | K::ControlChange(6 | 38 | 96..=101))
        };
        let heard = || {
            controls
                .iter()
                .filter(|(other, e)| reaches(*other, e.kind))
                .map(|(_, e)| e)
        };
        // A controller on a note's own tick is sent before the note.
        for e in heard().take_while(|e| state.at.is_some_and(|at| e.tick <= at)) {
            match e.kind {
                K::PolyPressure(_) => {}
                K::ControlChange(0) => state.bank[0] = Some(e.value),
                K::ControlChange(32) => state.bank[1] = Some(e.value),
                K::ProgramChange => state.program = Some((state.bank, e.value)),
                K::ControlChange(cc @ (6 | 38 | 96..=101)) => state.parameters.read(cc, e.value),
                kind => {
                    state.controls.insert(kind.order_key(), (kind, e.value));
                }
            }
        }
        state.controls.retain(|_, (k, v)| neutral(*k) != Some(*v));
        let follows = |wanted: fn(K) -> bool| heard().any(|e| e.tick >= start && wanted(e.kind));
        state.parameters.settle(follows(is_data_entry));
        // Without a program change in the bars, a chosen bank stays unused.
        if !follows(|k| k == K::ProgramChange) {
            state.bank = [None; 2];
        }
    }
    out
}

fn name(kind: K) -> String {
    match kind {
        K::PitchBend => "pitch bend".into(),
        K::ChannelPressure => "aftertouch".into(),
        K::ControlChange(1) => "mod wheel (CC 1)".into(),
        K::ControlChange(7) => "volume (CC 7)".into(),
        K::ControlChange(10) => "pan (CC 10)".into(),
        K::ControlChange(11) => "expression (CC 11)".into(),
        K::ControlChange(64) => "sustain pedal (CC 64)".into(),
        K::ControlChange(cc) => format!("CC {cc}"),
        K::PolyPressure(_) | K::ProgramChange => "controller".into(),
    }
}

/// The first difference, as what is heard and how to avoid it.
fn difference(was: &State, now: &State) -> Option<[String; 2]> {
    const UNSET: &str =
        "The song sets none before these bars, so none can be put back. Use it after them.";
    let rung = [
        "changes which notes the sustain pedal rings".into(),
        "Lift a pedal that it adds before them. Under the song's own pedal, keep the song's notes."
            .into(),
    ];
    if was.at != now.at {
        return Some(rung);
    }
    let keys: BTreeSet<_> = was.controls.keys().chain(now.controls.keys()).collect();
    for key in keys {
        let (old, new) = (was.controls.get(key), now.controls.get(key));
        if old == new {
            continue;
        }
        let Some((kind, _)) = old.or(new) else {
            continue;
        };
        let what = name(*kind);
        let value = |side: Option<&(K, i16)>| side.map(|(_, v)| *v).or(neutral(*kind));
        let heard = value(new).map_or_else(
            || format!("loses the song's {what}"),
            |v| format!("leaves the {what} at {v}"),
        );
        let fix = value(old).map_or_else(
            || UNSET.to_owned(),
            |v| format!("Put it back to {v} before them."),
        );
        return Some([heard, fix]);
    }
    if was.program != now.program || was.bank != now.bank {
        let fix = if was.program.is_some() {
            "Put the song's bank and program back before them."
        } else {
            UNSET
        };
        return Some([
            "leaves another sound (program or bank) selected".into(),
            fix.into(),
        ]);
    }
    if was.parameters != now.parameters {
        return Some([
            "leaves another bend range, tuning or other RPN/NRPN setting".into(),
            "Put the song's setting back before them, or leave it alone.".into(),
        ]);
    }
    if was.keys != now.keys {
        return Some([
            "leaves different key pressure on a held note".into(),
            "Put its poly pressure back before them.".into(),
        ]);
    }
    (was.rung != now.rung).then_some(rung)
}

/// Why `after` sounds different inside `ranges`, whose own notes and
/// controllers are unchanged. `None` when nothing is carried into them.
pub(super) fn conflict(before: &Project, after: &Project, ranges: &[[u64; 2]]) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    let (old, new) = (parts(before), parts(after));
    let same = |id: &u64| match (old.get(id), new.get(id)) {
        (Some(a), Some(b)) => a.controls == b.controls && a.notes == b.notes,
        (a, b) => a.is_none() && b.is_none(),
    };
    let meter = after.signature_map();
    for track in &after.tracks {
        for receiver in receivers(after, track) {
            if receiver.tracks.iter().all(|(id, _)| same(id)) {
                continue;
            }
            for &range in ranges {
                let was = states(&receiver, &old, range);
                let now = states(&receiver, &new, range);
                let channels: BTreeSet<_> = was.keys().chain(now.keys()).collect();
                for ch in channels {
                    let empty = State::default();
                    let Some([heard, fix]) =
                        difference(was.get(ch).unwrap_or(&empty), now.get(ch).unwrap_or(&empty))
                    else {
                        continue;
                    };
                    return Some(format!(
                        "This proposal affects protected material: on “{}” it {heard} when the protected bars start at {} (tick {}). {fix}",
                        track.name,
                        format_bar_beat_sixteenth(range[0], &meter),
                        range[0],
                    ));
                }
            }
        }
    }
    None
}
