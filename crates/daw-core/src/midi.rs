//! Standard MIDI File (`.mid`) import and export using `midly`.

mod channels;

use core::fmt;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

use crate::model::{MidiControlKind, MidiControlPoint, MidiNote, Project};
use crate::tempo::{TempoPoint, normalize_tempo_points};
use crate::time::{DEFAULT_BPM, PPQ, TimeSignature, clamp_bpm};

const MAX_MIDI_BYTES: u64 = 32 * 1024 * 1024;

/// A parsed MIDI track ready to import into a [`Project`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedMidiTrack {
    pub name: String,
    pub notes: Vec<MidiNote>,
    pub control_events: Vec<MidiControlPoint>,
    pub length_ticks: u64,
}

impl ImportedMidiTrack {
    /// Whether the file's EndOfTrack leaves a rest after the last note or
    /// controller. One MIDI clock (24 per quarter) of slack covers writers
    /// that put EndOfTrack one tick of their own resolution past that event.
    pub(crate) fn has_trailing_rest(&self) -> bool {
        const SLACK: u64 = PPQ as u64 / 24;
        let last_note = self.notes.iter().map(|n| n.end_tick()).max();
        let last_control = self.control_events.iter().map(|p| p.tick).max();
        let content_end = last_note.max(last_control).unwrap_or(0);
        self.length_ticks > content_end.saturating_add(SLACK)
    }
}

/// Parsed contents of a Standard MIDI File rescaled to OverDAW's `960` PPQ.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedMidi {
    pub bpm: Option<f64>,
    pub tempo_points: Vec<TempoPoint>,
    pub signature_points: Vec<crate::SignaturePoint>,
    /// Initial meter, including implicit 4/4 before a later change.
    pub time_signature: Option<TimeSignature>,
    pub tracks: Vec<ImportedMidiTrack>,
}

/// Errors encountered while reading, parsing, or writing `.mid` files.
#[derive(Debug)]
pub enum MidiFileError {
    Io(std::io::Error),
    Parse(midly::Error),
    UnsupportedTimecodeTiming,
    UnsupportedSequential,
    ImportLimit(&'static str),
    /// A delta time does not fit the SMF 28-bit field and would corrupt
    /// later event timing if clamped.
    DeltaTooLarge(u64),
    /// The project expands past the loop budgets; exporting would silently
    /// truncate repetitions, so it is refused instead.
    BudgetExceeded(String),
}

impl fmt::Display for MidiFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "MIDI file I/O error: {err}"),
            Self::Parse(err) => write!(f, "invalid Standard MIDI File: {err}"),
            Self::UnsupportedTimecodeTiming => {
                write!(
                    f,
                    "SMPTE timecode MIDI timing is unsupported (requires PPQ metrical)"
                )
            }
            Self::UnsupportedSequential => write!(
                f,
                "MIDI Format 2 contains independent sequential patterns; export them separately as Format 0 or 1"
            ),
            Self::ImportLimit(reason) => write!(f, "MIDI import limit exceeded: {reason}"),
            Self::DeltaTooLarge(delta) => write!(
                f,
                "MIDI event delta {delta} ticks exceeds the Standard MIDI File 28-bit limit"
            ),
            Self::BudgetExceeded(err) => write!(f, "project too large to export: {err}"),
        }
    }
}

impl std::error::Error for MidiFileError {}

impl From<std::io::Error> for MidiFileError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<midly::Error> for MidiFileError {
    fn from(value: midly::Error) -> Self {
        Self::Parse(value)
    }
}

/// Parses raw `.mid` bytes (SMF Format 0 or 1, Metrical PPQ) and rescales ticks to `PPQ = 960`.
pub fn import_midi_bytes(bytes: &[u8]) -> Result<ImportedMidi, MidiFileError> {
    decode(bytes, true).map(|(m, _, _, _)| m)
}

/// The same SMF decoder, preserving physical track indices and all channels
/// for single-clip interchange. Returns format, source PPQ and indexed parts.
pub fn clip_sources(bytes: &[u8]) -> Result<ClipSources, MidiFileError> {
    let (m, format, ppq, indices) = decode(bytes, false)?;
    Ok(ClipSources {
        format,
        ppq,
        parts: indices.into_iter().zip(m.tracks).collect(),
    })
}

pub struct ClipSources {
    pub format: u8,
    pub ppq: u64,
    pub parts: Vec<(usize, ImportedMidiTrack)>,
}

fn decode(
    bytes: &[u8],
    desktop_split: bool,
) -> Result<(ImportedMidi, u8, u64, Vec<usize>), MidiFileError> {
    let mut indices = Vec::new();
    if bytes.len() as u64 > MAX_MIDI_BYTES {
        return Err(MidiFileError::ImportLimit("file larger than 32 MiB"));
    }
    // Iterate raw events instead of constructing a second, unbounded SMF
    // tree. Count unmatched NoteOns too: they close at the end of the track.
    // midly 0.5.3 negates the SMPTE frame byte as an i8, which overflows (and
    // panics in debug builds) for 0x80. That value is no valid frame rate, so
    // refuse it here the way any other timecode file is refused.
    if let Some(at) = bytes.windows(4).position(|tag| tag == b"MThd")
        && bytes.get(at + 12) == Some(&0x80)
    {
        return Err(MidiFileError::UnsupportedTimecodeTiming);
    }
    let (header, raw_tracks) = midly::parse(bytes)?;
    if header.format == Format::Sequential {
        return Err(MidiFileError::UnsupportedSequential);
    }
    let source_ppq = match header.timing {
        Timing::Metrical(tpqn) if !desktop_split && tpqn.as_int() == 0 => {
            return Err(MidiFileError::ImportLimit("zero source PPQ"));
        }
        Timing::Metrical(tpqn) => u64::from(tpqn.as_int()).max(1),
        Timing::Timecode(_, _) => return Err(MidiFileError::UnsupportedTimecodeTiming),
    };

    let mut bpm: Option<f64> = None;
    let mut tempo_points = Vec::new();
    let mut time_signature: Option<TimeSignature> = None;
    let mut signature_points = Vec::new();
    let mut tracks = Vec::new();
    let mut temp_note_id = 1_u64;

    let mut notes_left = crate::MAX_COMPILED_NOTE_EVENTS / 2;
    let mut controls_left = crate::MAX_COMPILED_CONTROL_EVENTS;
    let mut events_left = 1_000_000_usize;
    for (track_idx, raw_track) in raw_tracks.enumerate() {
        let mut abs_src_tick = 0_u64;
        let mut track_name: Option<String> = None;
        let mut open_notes: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();
        let mut notes = Vec::new();
        let mut control_events = Vec::new();
        // Parallel channel tags (aligned with the pushes above) so a
        // multi-channel Format 0 track can split per channel afterwards.
        let mut note_channels: Vec<u8> = Vec::new();
        let mut control_channels: Vec<u8> = Vec::new();
        let mut channel_has_events = [false; 16];

        for ev in raw_track? {
            let ev = ev?;
            events_left = events_left
                .checked_sub(1)
                .ok_or(MidiFileError::ImportLimit("too many source events"))?;
            abs_src_tick = abs_src_tick.saturating_add(u64::from(ev.delta.as_int()));
            let tick = rescale_tick(abs_src_tick, source_ppq);

            match ev.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(us_per_beat)) => {
                    let us = us_per_beat.as_int();
                    if us > 0 {
                        let tempo = clamp_bpm(60_000_000.0 / f64::from(us));
                        if tick == 0 {
                            bpm = Some(tempo);
                        } else {
                            tempo_points.push(TempoPoint { tick, bpm: tempo });
                        }
                    }
                }
                TrackEventKind::Meta(MetaMessage::TimeSignature(
                    numerator,
                    denominator_pow,
                    _,
                    _,
                )) => {
                    let signature = TimeSignature {
                        numerator: numerator.max(1),
                        denominator: 1_u8 << denominator_pow.min(5),
                    };
                    if tick == 0 {
                        time_signature = Some(signature);
                    } else {
                        signature_points.push(crate::SignaturePoint { tick, signature });
                    }
                }
                TrackEventKind::Meta(MetaMessage::TrackName(name_bytes)) => {
                    let decoded = String::from_utf8_lossy(name_bytes).trim().to_owned();
                    if !decoded.is_empty() {
                        track_name = Some(decoded);
                    }
                }
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            notes_left = notes_left
                                .checked_sub(1)
                                .ok_or(MidiFileError::ImportLimit("too many notes"))?;
                            if let Some(slot) = channel_has_events.get_mut(usize::from(ch)) {
                                *slot = true;
                            }
                            open_notes
                                .entry((ch, key.as_int()))
                                .or_default()
                                .push_back((tick, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            if let Some((start_tick, velocity)) = open_notes
                                .get_mut(&(ch, key.as_int()))
                                .and_then(VecDeque::pop_front)
                            {
                                let duration = tick.saturating_sub(start_tick).max(1);
                                notes.push(MidiNote {
                                    id: temp_note_id,
                                    pitch: key.as_int(),
                                    velocity: velocity.clamp(1, 127),
                                    start_tick,
                                    duration_ticks: duration,
                                    channel: Some(ch),
                                });
                                note_channels.push(ch);
                                temp_note_id += 1;
                            }
                        }
                        message => {
                            let (kind, value) = match message {
                                MidiMessage::Controller { controller, value }
                                    if controller.as_int() <= 119 =>
                                {
                                    (
                                        MidiControlKind::ControlChange(controller.as_int()),
                                        i16::from(value.as_int()),
                                    )
                                }
                                MidiMessage::PitchBend { bend } => {
                                    (MidiControlKind::PitchBend, bend.as_int())
                                }
                                MidiMessage::ChannelAftertouch { vel } => {
                                    (MidiControlKind::ChannelPressure, i16::from(vel.as_int()))
                                }
                                MidiMessage::Aftertouch { key, vel } => (
                                    MidiControlKind::PolyPressure(key.as_int()),
                                    i16::from(vel.as_int()),
                                ),
                                MidiMessage::ProgramChange { program } => {
                                    (MidiControlKind::ProgramChange, i16::from(program.as_int()))
                                }
                                // Channel-mode controllers (120+) are not expression points.
                                _ => continue,
                            };
                            controls_left =
                                controls_left
                                    .checked_sub(1)
                                    .ok_or(MidiFileError::ImportLimit(
                                        "too many controller or program events",
                                    ))?;
                            channel_has_events[usize::from(ch)] = true;
                            control_events.push(MidiControlPoint {
                                id: temp_note_id,
                                tick,
                                kind,
                                value: kind.clamp_value(value),
                                channel: Some(ch),
                            });
                            control_channels.push(ch);
                            temp_note_id += 1;
                        }
                    }
                }
                _ => {}
            }
        }

        // Close any notes left open at end of track.
        let track_end_tick = rescale_tick(abs_src_tick, source_ppq);
        for ((ch, pitch), mut queue) in open_notes {
            while let Some((start_tick, velocity)) = queue.pop_front() {
                let duration = track_end_tick.saturating_sub(start_tick).max(1);
                notes.push(MidiNote {
                    id: temp_note_id,
                    pitch,
                    velocity: velocity.clamp(1, 127),
                    start_tick,
                    duration_ticks: duration,
                    channel: Some(ch),
                });
                note_channels.push(ch);
                temp_note_id += 1;
            }
        }

        // Format 0 packs every channel into one track: split per channel
        // (when more than one carries events) so each keeps independent
        // notes and bend/sustain controllers.
        // A Format 1 track can also address several GM patches. Keep ordinary
        // multichannel expression (including MPE) together if no PC is present.
        let split_channels = (header.format == Format::SingleTrack
            || control_events
                .iter()
                .any(|event| event.kind == MidiControlKind::ProgramChange))
            && channel_has_events.iter().filter(|&&b| b).count() > 1;
        if desktop_split && split_channels {
            let mut note_pairs: Vec<(u8, MidiNote)> =
                note_channels.into_iter().zip(notes).collect();
            note_pairs.sort_by_key(|(_, n)| (n.start_tick, n.pitch));
            let mut control_pairs: Vec<(u8, MidiControlPoint)> =
                control_channels.into_iter().zip(control_events).collect();
            control_pairs.sort_by_key(|(_, p)| (p.tick, p.kind.dispatch_order()));
            let base_name = track_name.unwrap_or_else(|| format!("MIDI Track {}", track_idx + 1));
            for ch in 0_u8..16 {
                if !channel_has_events[usize::from(ch)] {
                    continue;
                }
                let ch_notes: Vec<MidiNote> = note_pairs
                    .iter()
                    .filter(|(c, _)| *c == ch)
                    .map(|(_, n)| *n)
                    .collect();
                let ch_controls: Vec<MidiControlPoint> = control_pairs
                    .iter()
                    .filter(|(c, _)| *c == ch)
                    .map(|(_, p)| *p)
                    .collect();
                if ch_notes.is_empty() && ch_controls.is_empty() {
                    continue;
                }
                let max_note_end = ch_notes.iter().map(|n| n.end_tick()).max().unwrap_or(0);
                let max_control_end = ch_controls
                    .iter()
                    .map(|p| p.tick.saturating_add(1))
                    .max()
                    .unwrap_or(0);
                tracks.push(ImportedMidiTrack {
                    name: format!("{base_name} Ch{}", ch + 1),
                    notes: ch_notes,
                    control_events: ch_controls,
                    length_ticks: track_end_tick.max(max_note_end).max(max_control_end).max(1),
                });
            }
        } else if !notes.is_empty() || !control_events.is_empty() {
            indices.push(track_idx);
            notes.sort_by_key(|n| (n.start_tick, n.pitch));
            control_events.sort_by_key(|p| (p.tick, p.kind.dispatch_order()));
            let max_note_end = notes.iter().map(|n| n.end_tick()).max().unwrap_or(0);
            let max_control_end = control_events
                .iter()
                .map(|p| p.tick.saturating_add(1))
                .max()
                .unwrap_or(0);
            let length_ticks = track_end_tick.max(max_note_end).max(max_control_end).max(1);
            tracks.push(ImportedMidiTrack {
                name: track_name.unwrap_or_else(|| format!("MIDI Track {}", track_idx + 1)),
                notes,
                control_events,
                length_ticks,
            });
        }
        if tracks.len() > crate::MAX_TRACKS {
            return Err(MidiFileError::ImportLimit("too many musical tracks"));
        }
    }

    normalize_tempo_points(&mut tempo_points);
    if bpm.is_none() && !tempo_points.is_empty() {
        bpm = Some(DEFAULT_BPM);
    }
    crate::normalize_signature_points(&mut signature_points);
    if !signature_points.is_empty() {
        time_signature.get_or_insert(TimeSignature::default());
    }
    Ok((
        ImportedMidi {
            signature_points,
            bpm,
            tempo_points,
            time_signature,
            tracks,
        },
        u8::from(header.format == Format::Parallel),
        source_ppq,
        indices,
    ))
}

/// The single-port SMF channel this track's untagged events use when the whole
/// song is exported. Resolve it before removing the rest of the arrangement.
pub fn export_channel(project: &Project, track_id: u64) -> Option<u8> {
    project
        .tracks
        .iter()
        .zip(channels::plan(project))
        .find_map(|(track, channel)| (track.id == track_id).then_some(channel.as_int()))
}

/// Coincident state values in a lane keep the final value, but bank/program
/// and RPN/NRPN messages are ordered protocols. A selector after a same-tick
/// program affects the NEXT program; two Data Increments change state twice.
pub fn prepare_imported_controls(points: &mut Vec<MidiControlPoint>) -> usize {
    let before = points.len();
    points.sort_by_key(|p| p.dispatch_key());
    points.dedup_by(|later, kept| {
        if later.tick == kept.tick
            && later.kind == kept.kind
            && later.channel == kept.channel
            && !later.kind.is_bank_program()
            && !matches!(
                later.kind,
                MidiControlKind::ControlChange(6 | 38 | 96..=101)
            )
        {
            kept.value = later.value;
            true
        } else {
            false
        }
    });
    before - points.len()
}

/// Reads and parses a `.mid` file from disk.
pub fn import_midi_file(path: &Path) -> Result<ImportedMidi, MidiFileError> {
    let bytes = crate::file_io::read_limited(path, MAX_MIDI_BYTES, "MIDI")?;
    import_midi_bytes(&bytes)
}

/// Serializes `project` into an SMF Format 1 byte vector at `PPQ = 960`.
pub fn export_project_to_midi_bytes(project: &Project) -> Result<Vec<u8>, MidiFileError> {
    project
        .validate_loop_budgets()
        .map_err(MidiFileError::BudgetExceeded)?;
    let header = Header::new(Format::Parallel, Timing::Metrical(u15::new(PPQ as u16)));
    let mut smf = Smf::new(header);

    // Track 0: Conductor track carrying Tempo and Time Signature.
    let bpm = clamp_bpm(project.transport.bpm);
    let us_per_beat = (60_000_000.0 / bpm).round().clamp(1.0, 16_777_215.0) as u32;
    let sig = project.transport.time_signature;
    let denom_pow = (sig.denominator.max(1).trailing_zeros() as u8).min(7);

    let mut conductor_track = vec![
        TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(us_per_beat))),
        },
        TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::TimeSignature(
                sig.numerator.max(1),
                denom_pow,
                24,
                8,
            )),
        },
    ];
    let mut last_tick = 0;
    let mut points = project.tempo_points.clone();
    normalize_tempo_points(&mut points);
    let mut events: Vec<_> = points
        .into_iter()
        .map(|point| {
            let us = (60_000_000.0 / point.bpm).round() as u32;
            (point.tick, MetaMessage::Tempo(u24::new(us)))
        })
        .collect();
    let mut meters = project.signature_points.clone();
    crate::normalize_signature_points(&mut meters);
    events.extend(meters.into_iter().map(|p| {
        (
            p.tick,
            MetaMessage::TimeSignature(
                p.signature.numerator,
                p.signature.denominator.trailing_zeros() as u8,
                24,
                8,
            ),
        )
    }));
    events.sort_by_key(|event| event.0);
    for (tick, event) in events {
        conductor_track.push(TrackEvent {
            delta: smf_delta(tick.saturating_sub(last_tick))?,
            kind: TrackEventKind::Meta(event),
        });
        last_tick = tick;
    }
    conductor_track.push(TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    smf.tracks.push(conductor_track);

    // The parts in a Format 1 file share a receiver's channel state.
    // Resolve every part before writing, including channels used by later tracks.
    for (track, midi_channel) in project.tracks.iter().zip(channels::plan(project)) {
        if track.is_group() || track.is_return() {
            continue;
        }
        #[derive(Clone, Copy)]
        enum ExportEvent {
            NoteOn {
                pitch: u8,
                vel: u8,
                channel: u4,
            },
            NoteOff {
                pitch: u8,
                channel: u4,
            },
            Control {
                kind: MidiControlKind,
                value: i16,
                channel: u4,
            },
        }
        // (tick, order, event): controllers first at a tick (sustain down /
        // bend before the note it shapes), then NoteOff, NoteOn, and per-key
        // pressure after the voice it addresses exists (as in live playback).
        let mut events: Vec<(u64, u8, ExportEvent)> = Vec::new();

        let mut track_end_tick = 0_u64;
        for clip in &track.clips {
            if clip.length_ticks == 0 || clip.muted {
                continue;
            }
            track_end_tick = track_end_tick.max(clip.start_tick.saturating_add(clip.length_ticks));
            for (point, local) in clip.effective_control_occurrences() {
                if point.kind.is_persistable() {
                    events.push((
                        clip.start_tick.saturating_add(local),
                        if matches!(point.kind, MidiControlKind::PolyPressure(_)) {
                            3
                        } else {
                            0
                        },
                        ExportEvent::Control {
                            kind: point.kind,
                            value: point.kind.clamp_value(point.value),
                            channel: point
                                .channel
                                .map_or(midi_channel, |channel| u4::new(channel.min(15))),
                        },
                    ));
                }
            }
            for (note, occ_start, occ_end) in clip.effective_note_occurrences() {
                let start = clip.start_tick.saturating_add(occ_start);
                let end = clip.start_tick.saturating_add(occ_end);
                if end <= start {
                    continue;
                }
                let pitch = note.pitch.min(127);
                let vel = note.velocity.clamp(1, 127);
                let channel = note
                    .channel
                    .map_or(midi_channel, |channel| u4::new(channel.min(15)));
                events.push((
                    start,
                    2,
                    ExportEvent::NoteOn {
                        pitch,
                        vel,
                        channel,
                    },
                ));
                events.push((end, 1, ExportEvent::NoteOff { pitch, channel }));
            }
        }

        events.sort_by_key(|(tick, order, event)| {
            (
                *tick,
                *order,
                match event {
                    ExportEvent::Control { kind, .. } => kind.dispatch_order(),
                    _ => 0,
                },
            )
        });

        let mut midi_track = Vec::with_capacity(events.len() + 2);
        midi_track.push(TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::TrackName(track.name.as_bytes())),
        });

        let mut prev_tick = 0_u64;
        for (tick, _order, event) in events {
            let delta = smf_delta(tick.saturating_sub(prev_tick))?;
            prev_tick = tick;
            let (channel, message) = match event {
                ExportEvent::NoteOn {
                    pitch,
                    vel,
                    channel,
                } => (
                    channel,
                    MidiMessage::NoteOn {
                        key: u7::new(pitch),
                        vel: u7::new(vel),
                    },
                ),
                ExportEvent::NoteOff { pitch, channel } => (
                    channel,
                    MidiMessage::NoteOff {
                        key: u7::new(pitch),
                        vel: u7::new(0),
                    },
                ),
                ExportEvent::Control {
                    kind: MidiControlKind::ControlChange(cc),
                    value,
                    channel,
                } => (
                    channel,
                    MidiMessage::Controller {
                        controller: u7::new(cc.min(127)),
                        value: u7::new(value.clamp(0, 127) as u8),
                    },
                ),
                ExportEvent::Control {
                    kind: MidiControlKind::ProgramChange,
                    value,
                    channel,
                } => (
                    channel,
                    MidiMessage::ProgramChange {
                        program: u7::new(value.clamp(0, 127) as u8),
                    },
                ),
                ExportEvent::Control {
                    kind: MidiControlKind::PitchBend,
                    value,
                    channel,
                } => (
                    channel,
                    MidiMessage::PitchBend {
                        bend: midly::PitchBend::from_int(value.clamp(-8192, 8191)),
                    },
                ),
                ExportEvent::Control {
                    kind: MidiControlKind::ChannelPressure,
                    value,
                    channel,
                } => (
                    channel,
                    MidiMessage::ChannelAftertouch {
                        vel: u7::new(value.clamp(0, 127) as u8),
                    },
                ),
                ExportEvent::Control {
                    kind: MidiControlKind::PolyPressure(pitch),
                    value,
                    channel,
                } => (
                    channel,
                    MidiMessage::Aftertouch {
                        key: u7::new(pitch.min(127)),
                        vel: u7::new(value.clamp(0, 127) as u8),
                    },
                ),
            };
            midi_track.push(TrackEvent {
                delta,
                kind: TrackEventKind::Midi { channel, message },
            });
        }

        // The final rest is part of the arrangement, even if no event sounds there.
        midi_track.push(TrackEvent {
            delta: smf_delta(track_end_tick.saturating_sub(prev_tick))?,
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });

        smf.tracks.push(midi_track);
    }

    let mut out = Vec::new();
    smf.write_std(&mut out)?;
    Ok(out)
}

/// Exports `project` to a Standard MIDI File on disk.
pub fn export_project_to_midi_file(project: &Project, path: &Path) -> Result<(), MidiFileError> {
    let bytes = export_project_to_midi_bytes(project)?;
    crate::file_io::write_atomically(path, &bytes, true)?;
    Ok(())
}

fn smf_delta(ticks: u64) -> Result<u28, MidiFileError> {
    if ticks > u64::from(u28::max_value().as_int()) {
        return Err(MidiFileError::DeltaTooLarge(ticks));
    }
    Ok(u28::new(ticks as u32))
}

fn rescale_tick(src_tick: u64, src_ppq: u64) -> u64 {
    if src_ppq == u64::from(PPQ) {
        return src_tick;
    }
    ((src_tick as f64) * f64::from(PPQ) / (src_ppq as f64)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_midi(format: Format, tracks: Vec<Vec<TrackEvent<'static>>>) -> Vec<u8> {
        let mut smf = Smf::new(Header::new(format, Timing::Metrical(u15::new(960))));
        smf.tracks = tracks;
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        bytes
    }

    fn message(delta: u32, channel: u8, message: MidiMessage) -> TrackEvent<'static> {
        TrackEvent {
            delta: u28::new(delta),
            kind: TrackEventKind::Midi {
                channel: u4::new(channel),
                message,
            },
        }
    }

    #[test]
    fn a_timecode_header_with_frame_byte_0x80_is_refused_not_a_panic() {
        let mut bytes = test_midi(Format::SingleTrack, vec![vec![]]);
        bytes[12] = 0x80;
        bytes[13] = 0x00;
        assert!(matches!(
            import_midi_bytes(&bytes),
            Err(MidiFileError::UnsupportedTimecodeTiming)
        ));
    }

    #[test]
    fn sequential_patterns_are_refused_before_their_tempos_can_be_merged() {
        let pattern = |tempo| {
            vec![
                TrackEvent {
                    delta: u28::new(0),
                    kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(tempo))),
                },
                message(
                    0,
                    0,
                    MidiMessage::NoteOn {
                        key: u7::new(64),
                        vel: u7::new(90),
                    },
                ),
                TrackEvent {
                    delta: u28::new(480),
                    kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
                },
            ]
        };
        let bytes = test_midi(Format::Sequential, vec![pattern(500_000), pattern(800_000)]);
        let err = import_midi_bytes(&bytes).unwrap_err().to_string();
        assert!(
            err.contains("Format 2") && err.contains("sequential"),
            "{err}"
        );
    }

    #[test]
    fn ordered_bank_program_commands_survive_import_save_compile_and_export() {
        use MidiControlKind::{ControlChange as Cc, ProgramChange as Pc};
        let cc = |n, value| MidiMessage::Controller {
            controller: u7::new(n),
            value: u7::new(value),
        };
        let pc = MidiMessage::ProgramChange {
            program: u7::new(0),
        };
        let bytes = test_midi(
            Format::SingleTrack,
            vec![vec![
                message(0, 0, cc(0, 0)),
                message(0, 0, cc(32, 2)),
                message(0, 0, pc),
                message(0, 0, cc(0, 1)),
                message(0, 0, cc(32, 3)),
                message(
                    120,
                    0,
                    MidiMessage::NoteOn {
                        key: u7::new(60),
                        vel: u7::new(100),
                    },
                ),
                message(
                    240,
                    0,
                    MidiMessage::NoteOff {
                        key: u7::new(60),
                        vel: u7::new(0),
                    },
                ),
                message(120, 0, pc),
                TrackEvent {
                    delta: u28::new(480),
                    kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
                },
            ]],
        );
        let expected = [
            (0, Cc(0), 0),
            (0, Cc(32), 2),
            (0, Pc, 0),
            (0, Cc(0), 1),
            (0, Cc(32), 3),
            (480, Pc, 0),
        ];
        let points = |p: &[MidiControlPoint]| {
            p.iter()
                .map(|x| (x.tick, x.kind, x.value))
                .collect::<Vec<_>>()
        };
        let mut imported = clip_sources(&bytes).unwrap().parts.remove(0).1;
        assert_eq!(prepare_imported_controls(&mut imported.control_events), 0);
        assert_eq!(points(&imported.control_events), expected);
        let mut project = Project::default();
        project.tracks.clear();
        project.import_midi(import_midi_bytes(&bytes).unwrap());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("banked.overdaw");
        project.save_to_file(&path).unwrap();
        let project = Project::load_from_file(&path).unwrap();
        assert_eq!(points(&project.tracks[0].clips[0].control_events), expected);
        assert_eq!(
            project
                .compile_sequence()
                .control_events
                .iter()
                .map(|x| (x.tick, x.kind, x.value))
                .collect::<Vec<_>>(),
            expected
        );
        let roundtrip = export_project_to_midi_bytes(&project).unwrap();
        assert_eq!(
            points(
                &clip_sources(&roundtrip)
                    .unwrap()
                    .parts
                    .remove(0)
                    .1
                    .control_events
            ),
            expected
        );
    }

    #[test]
    fn timed_programs_and_percussion_survive_project_save_and_midi_export() {
        let change = |program| MidiMessage::ProgramChange {
            program: u7::new(program),
        };
        let note = |key| MidiMessage::NoteOn {
            key: u7::new(key),
            vel: u7::new(80),
        };
        for format in [Format::SingleTrack, Format::Parallel] {
            let bytes = test_midi(
                format,
                vec![vec![
                    message(
                        0,
                        2,
                        MidiMessage::Controller {
                            controller: u7::new(0),
                            value: u7::new(3),
                        },
                    ),
                    message(0, 2, change(40)),
                    message(0, 2, note(60)),
                    message(0, 9, change(8)),
                    message(0, 9, note(36)),
                    message(480, 2, change(48)),
                    message(0, 2, note(64)),
                    TrackEvent {
                        delta: u28::new(240),
                        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
                    },
                ]],
            );
            let mut project = Project::default();
            project.tracks.clear();
            let dir = tempfile::tempdir().unwrap();
            let input = dir.path().join("patches.mid");
            std::fs::write(&input, bytes).unwrap();
            let ids = project.import_midi(import_midi_file(&input).unwrap());
            let saved = dir.path().join("roundtrip.overdaw");
            project.save_to_file(&saved).unwrap();
            let project = Project::load_from_file(&saved).unwrap();
            let out = export_project_to_midi_bytes(&project).unwrap();
            let out = Smf::parse(&out).unwrap();
            let mut changes = Vec::new();
            for track in out.tracks {
                let mut tick = 0;
                for ev in track {
                    tick += ev.delta.as_int();
                    if let TrackEventKind::Midi {
                        channel,
                        message: MidiMessage::ProgramChange { program },
                    } = ev.kind
                    {
                        changes.push((channel.as_int(), tick, program.as_int()));
                    }
                }
            }
            assert_eq!(changes, [(2, 0, 40), (2, 480, 48), (9, 0, 8)]);
            assert_eq!(ids.len(), 2);
            assert_eq!(project.track(ids[0]).unwrap().midi_output_channel, 2);
            let drums = project.track(ids[1]).unwrap();
            assert_eq!(drums.midi_output_channel, 9);
            assert_eq!(drums.clips[0].notes[0].channel, Some(9));
            assert_eq!(
                project.track(ids[0]).unwrap().clips[0].control_events[0].kind,
                MidiControlKind::ControlChange(0)
            );
        }
    }

    #[test]
    fn controller_import_preflights_existing_loop_repetitions_before_adopting_tempo() {
        // 100 points x 2,500 repeats exactly fills the controller budget.
        let mut project = Project::default();
        let track = project.add_track("Expression").unwrap();
        let clip = project.add_clip(track, "Loop", 0, 960 * 2_500).unwrap();
        for tick in 0..100 {
            project
                .add_control_point(track, clip, MidiControlKind::PitchBend, tick, 10)
                .unwrap();
        }
        let c = project.clip_mut(track, clip).unwrap();
        c.looped = true;
        c.loop_length_ticks = Some(960);
        assert!(project.validate_loop_budgets().is_ok());
        let bytes = test_midi(
            Format::SingleTrack,
            vec![vec![
                TrackEvent {
                    delta: u28::new(0),
                    kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(800_000))),
                },
                message(0, 2, MidiMessage::ChannelAftertouch { vel: u7::new(97) }),
                TrackEvent {
                    delta: u28::new(480),
                    kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
                },
            ]],
        );
        let imported = import_midi_bytes(&bytes).unwrap();
        let before = project.clone();
        assert!(project.import_midi(imported.clone()).is_empty());
        assert_eq!(project, before);
        project.clip_mut(track, clip).unwrap().muted = true;
        assert_eq!(project.import_midi(imported).len(), 1);
        assert!(project.validate_loop_budgets().is_ok());
    }

    #[test]
    fn signature_map_round_trip_interleaves_tempo_and_meter() {
        let mut project = Project::demo_4bar();
        project.signature_points = vec![
            crate::SignaturePoint {
                tick: 3840,
                signature: TimeSignature {
                    numerator: 7,
                    denominator: 8,
                },
            },
            crate::SignaturePoint {
                tick: 7200,
                signature: TimeSignature::default(),
            },
        ];
        project.tempo_points = vec![
            TempoPoint {
                tick: 3840,
                bpm: 100.0,
            },
            TempoPoint {
                tick: 4800,
                bpm: 120.0,
            },
        ];
        let parsed = import_midi_bytes(&export_project_to_midi_bytes(&project).unwrap()).unwrap();
        assert_eq!(parsed.signature_points, project.signature_points);
        assert_eq!(parsed.tempo_points, project.tempo_points);
        let mut destination = Project::demo_4bar();
        destination.tracks.clear();
        assert!(!destination.import_midi(parsed).is_empty());
        assert_eq!(destination.signature_map(), project.signature_map());
        let json = serde_json::to_string(&project).unwrap();
        assert_eq!(
            serde_json::from_str::<Project>(&json)
                .unwrap()
                .signature_map(),
            project.signature_map()
        );
    }

    #[test]
    fn midi_export_and_import_round_trip_preserves_bpm_tracks_and_notes() {
        let mut project = Project::demo_4bar();
        project.transport.bpm = 136.0;
        project.tempo_points = vec![
            TempoPoint {
                tick: 3_840,
                bpm: 125.0,
            },
            TempoPoint {
                tick: 7_680,
                bpm: 150.0,
            },
        ];
        let t2 = project.add_track("Counter Melody").unwrap();
        let c2 = project.add_clip(t2, "Melody", 960, 3_840).unwrap();
        project.add_note(t2, c2, 72, 112, 0, 480).unwrap();
        project.add_note(t2, c2, 76, 98, 480, 960).unwrap();

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");

        let imported_bpm = imported.bpm.expect("tempo extracted");
        assert!((imported_bpm - 136.0).abs() < 0.05, "bpm={imported_bpm}");
        assert_eq!(imported.tempo_points, project.tempo_points);
        assert_eq!(imported.tracks.len(), 2);
        assert_eq!(imported.tracks[0].name, "Lead Synth");
        assert_eq!(imported.tracks[1].name, "Counter Melody");
        assert_eq!(
            imported.tracks[0].notes.len(),
            project.tracks[0].clips[0].notes.len()
        );
        assert_eq!(imported.tracks[1].notes.len(), 2);
        assert_eq!(imported.tracks[1].notes[0].pitch, 72);
        assert_eq!(imported.tracks[1].notes[0].velocity, 112);
        assert_eq!(imported.tracks[1].notes[0].start_tick, 960);
        assert_eq!(imported.tracks[1].notes[0].duration_ticks, 480);
    }

    #[test]
    fn midi_export_preserves_explicit_note_and_controller_channels() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
        }
        let track = project.tracks[0].id;
        let clip = project.add_clip(track, "Channels", 0, 1_920).unwrap();
        project
            .add_note_with_channel(track, clip, 60, 100, 0, 480, Some(3))
            .unwrap();
        project
            .add_note_with_channel(track, clip, 64, 100, 480, 480, None)
            .unwrap();
        project
            .add_control_point_with_channel(
                track,
                clip,
                MidiControlKind::ControlChange(1),
                0,
                99,
                Some(5),
            )
            .unwrap();
        project
            .add_control_point_with_channel(
                track,
                clip,
                MidiControlKind::PitchBend,
                240,
                4_096,
                Some(6),
            )
            .unwrap();

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let imported_track = &imported.tracks[0];
        let explicit = imported_track
            .notes
            .iter()
            .find(|note| note.pitch == 60)
            .expect("explicit-channel note exported");
        assert_eq!(explicit.channel, Some(3));
        let fallback = imported_track
            .notes
            .iter()
            .find(|note| note.pitch == 64)
            .expect("default-channel note exported");
        assert_eq!(
            fallback.channel,
            Some(0),
            "a channel-less note exports on the track's assigned channel"
        );
        assert!(
            imported_track
                .control_events
                .iter()
                .any(|point| point.kind == MidiControlKind::ControlChange(1)
                    && point.value == 99
                    && point.channel == Some(5))
        );
        assert!(
            imported_track
                .control_events
                .iter()
                .any(|point| point.kind == MidiControlKind::PitchBend
                    && point.value == 4_096
                    && point.channel == Some(6))
        );
    }

    #[test]
    fn midi_export_skips_muted_clips() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                clip.muted = true;
            }
        }
        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let total_notes: usize = imported.tracks.iter().map(|t| t.notes.len()).sum();
        assert_eq!(total_notes, 0, "muted clips export no note events");
    }

    #[test]
    fn midi_export_tiles_looped_clips() {
        let mut project = Project::demo_4bar();
        for track in &mut project.tracks {
            track.clips.clear();
        }
        let track_id = project.tracks[0].id;
        let clip_id = project.add_clip(track_id, "Loop", 0, 3_840).unwrap();
        project
            .add_note(track_id, clip_id, 60, 100, 0, 480)
            .unwrap();
        {
            let clip = project.clip_mut(track_id, clip_id).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(960);
        }
        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let starts: Vec<u64> = imported.tracks[0]
            .notes
            .iter()
            .map(|note| note.start_tick)
            .collect();
        assert_eq!(
            starts,
            vec![0, 960, 1920, 2880],
            "four repetitions exported"
        );
    }

    #[test]
    fn midi_import_rescales_480_ppq_to_960_ppq_accurately() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::TrackName(b"480 PPQ Track")),
            },
            TrackEvent {
                delta: u28::new(240), // half-beat at 480 PPQ -> 480 ticks at 960 PPQ
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(64),
                        vel: u7::new(90),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(480), // 1 beat duration at 480 PPQ -> 960 ticks at 960 PPQ
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(64),
                        vel: u7::new(0), // running-status NoteOff convention
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);

        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(imported.tracks.len(), 1);
        assert_eq!(imported.tracks[0].name, "480 PPQ Track");
        let n = &imported.tracks[0].notes[0];
        assert_eq!(n.pitch, 64);
        assert_eq!(n.velocity, 90);
        assert_eq!(n.start_tick, 480);
        assert_eq!(n.duration_ticks, 960);
    }

    #[test]
    fn format0_two_channels_split_and_time_signature_parsed() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        let ev = |delta: u32, channel: u8, message: MidiMessage| TrackEvent {
            delta: u28::new(delta),
            kind: TrackEventKind::Midi {
                channel: u4::new(channel),
                message,
            },
        };
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::TimeSignature(3, 2, 24, 8)), // 2^2=4
            },
            ev(
                0,
                0,
                MidiMessage::NoteOn {
                    key: u7::new(60),
                    vel: u7::new(100),
                },
            ),
            ev(
                0,
                0,
                MidiMessage::Controller {
                    controller: u7::new(64),
                    value: u7::new(127),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::NoteOn {
                    key: u7::new(72),
                    vel: u7::new(90),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::PitchBend {
                    bend: midly::PitchBend::from_int(4096),
                },
            ),
            ev(
                480,
                0,
                MidiMessage::NoteOff {
                    key: u7::new(60),
                    vel: u7::new(0),
                },
            ),
            ev(
                0,
                1,
                MidiMessage::NoteOff {
                    key: u7::new(72),
                    vel: u7::new(0),
                },
            ),
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(
            imported.time_signature,
            Some(TimeSignature {
                numerator: 3,
                denominator: 4,
            })
        );
        assert_eq!(imported.tracks.len(), 2, "channels split into tracks");
        let ch1 = &imported.tracks[0];
        assert_eq!(ch1.notes.len(), 1);
        assert_eq!(ch1.notes[0].pitch, 60);
        assert!(
            ch1.control_events
                .iter()
                .any(|p| p.kind == MidiControlKind::ControlChange(64) && p.value == 127),
            "channel 1 keeps its sustain pedal"
        );
        assert!(
            ch1.control_events
                .iter()
                .all(|p| p.kind != MidiControlKind::PitchBend),
            "no bend leaks into channel 1"
        );
        let ch2 = &imported.tracks[1];
        assert_eq!(ch2.notes[0].pitch, 72);
        assert!(
            ch2.control_events
                .iter()
                .any(|p| p.kind == MidiControlKind::PitchBend && p.value == 4096),
            "channel 2 keeps its own bend"
        );

        // Applying to an empty project adopts the 3/4 meter.
        let mut project = Project::default();
        for track in &mut project.tracks {
            track.clips.clear();
            track.audio_clips.clear();
            track.frozen = None;
        }
        project.tempo_points.clear();
        project.import_midi(imported);
        assert_eq!(project.transport.time_signature.numerator, 3);
        assert_eq!(project.transport.time_signature.denominator, 4);
    }

    #[test]
    fn midi_round_trip_preserves_sustain_mod_and_pitch_bend() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Expressive").unwrap();
        let c2 = project.add_clip(t2, "Wiggle", 0, 3_840).unwrap();
        project.add_note(t2, c2, 60, 100, 0, 960).unwrap();
        for (kind, tick, value) in [
            (MidiControlKind::ControlChange(64), 0_u64, 127),
            (MidiControlKind::PitchBend, 120, 4096),
            (MidiControlKind::ControlChange(1), 240, 90),
            (MidiControlKind::ControlChange(64), 480, 0),
            (MidiControlKind::PitchBend, 960, -8192),
            (MidiControlKind::ControlChange(11), 1_440, 77),
        ] {
            project
                .add_control_point(t2, c2, kind, tick, value)
                .unwrap();
        }

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let track = imported
            .tracks
            .iter()
            .find(|t| t.name == "Expressive")
            .expect("expressive track imported");
        let got: Vec<_> = track
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, MidiControlKind::ControlChange(64), 127),
                (120, MidiControlKind::PitchBend, 4096),
                (240, MidiControlKind::ControlChange(1), 90),
                (480, MidiControlKind::ControlChange(64), 0),
                (960, MidiControlKind::PitchBend, -8192),
                (1_440, MidiControlKind::ControlChange(11), 77),
            ]
        );
        assert_eq!(track.notes.len(), 1);
    }

    #[test]
    fn midi_round_trip_preserves_channel_and_poly_pressure() {
        let mut project = Project::demo_4bar();
        let t2 = project.add_track("Pressure").unwrap();
        let c2 = project.add_clip(t2, "Squeeze", 0, 3_840).unwrap();
        project.add_note(t2, c2, 60, 100, 0, 960).unwrap();
        for (kind, tick, value, channel) in [
            (MidiControlKind::ChannelPressure, 0_u64, 10, None),
            (MidiControlKind::PolyPressure(60), 120, 99, None),
            (MidiControlKind::ChannelPressure, 480, 127, Some(14)),
            (MidiControlKind::PolyPressure(64), 720, 1, Some(14)),
        ] {
            project
                .add_control_point_with_channel(t2, c2, kind, tick, value, channel)
                .unwrap();
        }

        let bytes = export_project_to_midi_bytes(&project).expect("export MIDI");
        let imported = import_midi_bytes(&bytes).expect("import MIDI");
        let track = imported
            .tracks
            .iter()
            .find(|t| t.name == "Pressure")
            .expect("pressure track imported");
        let got: Vec<_> = track
            .control_events
            .iter()
            .map(|p| (p.tick, p.kind, p.value, p.channel == Some(14)))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, MidiControlKind::ChannelPressure, 10, false),
                (120, MidiControlKind::PolyPressure(60), 99, false),
                (480, MidiControlKind::ChannelPressure, 127, true),
                (720, MidiControlKind::PolyPressure(64), 1, true),
            ]
        );
    }

    #[test]
    fn midi_import_drops_channel_mode_controllers() {
        let header = Header::new(Format::SingleTrack, Timing::Metrical(u15::new(480)));
        let mut smf = Smf::new(header);
        smf.tracks.push(vec![
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::Controller {
                        controller: u7::new(64),
                        value: u7::new(127),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::Controller {
                        controller: u7::new(123),
                        value: u7::new(0),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(480),
                kind: TrackEventKind::Midi {
                    channel: u4::new(0),
                    message: MidiMessage::NoteOn {
                        key: u7::new(60),
                        vel: u7::new(90),
                    },
                },
            },
            TrackEvent {
                delta: u28::new(0),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ]);
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        let imported = import_midi_bytes(&bytes).unwrap();
        assert_eq!(imported.tracks.len(), 1);
        let got: Vec<_> = imported.tracks[0]
            .control_events
            .iter()
            .map(|p| (p.kind, p.value))
            .collect();
        assert_eq!(got, vec![(MidiControlKind::ControlChange(64), 127)]);
    }

    #[test]
    fn midi_export_refuses_a_project_past_the_loop_budget() {
        let mut project = Project::demo_4bar();
        let track = project.tracks[0].id;
        let clip = project.tracks[0].clips[0].id;
        let clip = project.clip_mut(track, clip).unwrap();
        clip.looped = true;
        clip.loop_length_ticks = Some(960);
        clip.length_ticks = 960 * 5_000;
        assert!(matches!(
            export_project_to_midi_bytes(&project),
            Err(MidiFileError::BudgetExceeded(_))
        ));
    }
}
