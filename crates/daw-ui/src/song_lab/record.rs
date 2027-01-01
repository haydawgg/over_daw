use super::*;
use crate::tuner::{TunerReading, detect_pitch};
use daw_core::{
    AudioClip, DecodedAudio, TempoMap, TempoPoint,
    model::{NamedComp, TakeChoice},
};
use daw_transcribe::{
    AudioBuffer, extract_tempo_points, ingest::resample, transcribe::estimate_tempo_and_phase,
};
use std::sync::Arc;

pub(super) fn save_comp(p: &mut Project, track: u64, name: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 160 || p.song_lab.comps.len() >= 32 {
        return Err("Enter a short name. Up to 32 comps per project.");
    }
    if p.song_lab
        .comps
        .iter()
        .any(|c| c.track == track && c.name == name)
    {
        return Err("Choose another name.");
    }
    let t = p
        .track(track)
        .filter(|t| t.accepts_clips() && t.edit_group == 0)
        .ok_or("Choose an ungrouped, unfrozen track.")?;
    let mut choices = Vec::new();
    for c in t.audio_clips.iter().filter(|c| c.takes.len() > 1) {
        let take = c.takes.get(c.active_take).ok_or("Invalid take.")?;
        if !c.warp_markers.is_empty() || c.looped {
            return Err("Use unwarped, non-looped takes.");
        }
        choices.push(TakeChoice {
            clip: c.id,
            start: c.start_tick,
            end: c.end_tick(),
            index: c.active_take,
            take_name: take.name.clone(),
            count: c.takes.len(),
        });
    }
    if choices.is_empty() || choices.len() > 256 {
        return Err("Choose a track with 1–256 audio take stacks.");
    }
    p.song_lab.comps.push(NamedComp {
        track,
        name: name.to_owned(),
        choices,
    });
    Ok(())
}

pub(super) fn recall(p: &mut Project, index: usize, track: u64) -> Result<(), &'static str> {
    let comp = p
        .song_lab
        .comps
        .get(index)
        .filter(|c| c.track == track)
        .ok_or("Select the original track.")?;
    let t = p
        .track(track)
        .filter(|t| t.accepts_clips() && t.edit_group == 0)
        .ok_or("Choose the original ungrouped track.")?;
    let mut switches = Vec::new();
    for choice in &comp.choices {
        // A later swipe may have divided the original stack into several
        // pieces. Only accept exact, contiguous coverage with the same lanes.
        let mut pieces: Vec<_> = t
            .audio_clips
            .iter()
            .filter(|c| {
                c.takes.len() > 1 && c.start_tick < choice.end && c.end_tick() > choice.start
            })
            .collect();
        pieces.sort_by_key(|c| c.start_tick);
        let mut tick = choice.start;
        for (i, c) in pieces.iter().enumerate() {
            if (i == 0 && c.id != choice.clip)
                || tick != c.start_tick
                || c.takes.len() != choice.count
                || c.takes
                    .get(choice.index)
                    .is_none_or(|take| take.name != choice.take_name)
                || !c.warp_markers.is_empty()
                || c.looped
            {
                return Err("Take layout changed. Save a new comp.");
            }
            tick = c.end_tick();
            if c.active_take != choice.index {
                switches.push((c.id, choice.index));
            }
        }
        if tick != choice.end {
            return Err("A take is missing or trimmed.");
        }
    }
    for (id, take) in switches {
        if !p.set_audio_clip_take(track, id, take) {
            return Err("Could not switch takes.");
        }
    }
    Ok(())
}

pub(super) struct Input {
    pub track: u64,
    pub clip: AudioClip,
    pub source: Arc<DecodedAudio>,
    pub map: TempoMap,
    pub meter: daw_core::TimeSignature,
}
impl Input {
    pub fn matches(&self, p: &Project) -> bool {
        p.audio_clip(self.track, self.clip.id) == Some(&self.clip)
            && p.tempo_map() == self.map
            && p.transport.time_signature == self.meter
            && p.track(self.track)
                .is_some_and(|t| t.accepts_clips() && t.edit_group == 0)
    }
    pub fn scan(self, pitch: bool) -> Result<Scan, &'static str> {
        let (from, to) = self.clip.heard_source_window(&self.map);
        let rate = self.source.sample_rate;
        if !(8_000..=192_000).contains(&rate) || !(0.08..=90.0).contains(&(to - from)) {
            return Err("Select 80 ms to 90 s of audio at 8–192 kHz.");
        }
        let frame = |s: f64| (s * f64::from(rate)).round() as usize;
        let range = frame(from)..frame(to).min(self.source.left_slice().len());
        let left = self
            .source
            .left_slice()
            .get(range.clone())
            .ok_or("Source window unavailable.")?;
        let right = self
            .source
            .right_slice()
            .get(range)
            .ok_or("Source window unavailable.")?;
        let mono = left.iter().zip(right).map(|(l, r)| (l + r) * 0.5).collect();
        let audio = resample(&AudioBuffer::new(rate, vec![mono]), 12_000, 1)
            .map_err(|_| "Cannot resample this clip.")?;
        let result = if pitch {
            let notes = segments(&audio.mono());
            if notes.is_empty() {
                return Err("No sustained notes found. Try a dry solo voice.");
            }
            Analysis::Pitch(notes)
        } else {
            let (bpm, phase) = estimate_tempo_and_phase(&audio)
                .ok_or("No steady beat. Try a longer rhythmic recording.")?;
            let mut points = extract_tempo_points(&audio, bpm, phase, self.meter.numerator);
            let detected = TempoMap::new(bpm, &points);
            for point in &mut points {
                point.tick = detected.seconds_to_tick(detected.tick_to_seconds(point.tick) + phase);
            }
            Analysis::Tempo { bpm, points, phase }
        };
        Ok(Scan {
            input: self,
            result,
        })
    }
}
pub(super) struct Scan {
    pub input: Input,
    pub result: Analysis,
}
pub(super) enum Analysis {
    Pitch(Vec<Region>),
    Tempo {
        bpm: f64,
        points: Vec<TempoPoint>,
        phase: f64,
    },
}
#[derive(Clone, Copy)]
pub(super) struct Region {
    pub start: f64,
    pub end: f64,
    pub reading: TunerReading,
}

// 60 ms windows at 12 kHz, every 30 ms. Ignore isolated hits and leave
// the outer edges alone. Use median cents so a wobble doesn't set the pitch.
fn segments(samples: &[f32]) -> Vec<Region> {
    let frames: Vec<_> = samples
        .windows(720)
        .step_by(360)
        .map(|w| detect_pitch(w, 12_000).and_then(TunerReading::from_freq))
        .collect();
    let mut notes = Vec::new();
    let mut i = 0;
    while i < frames.len() {
        let Some(first) = frames[i] else {
            i += 1;
            continue;
        };
        let start = i;
        let mut readings = Vec::new();
        while let Some(Some(r)) = frames.get(i)
            && r.midi_note == first.midi_note
        {
            readings.push(*r);
            i += 1;
        }
        if readings.len() >= 3 {
            readings.sort_by(|a, b| a.cents.total_cmp(&b.cents));
            notes.push(Region {
                start: start as f64 * 0.03 + 0.015,
                end: i as f64 * 0.03 + 0.015,
                reading: readings[readings.len() / 2],
            });
        }
    }
    notes
}

pub(super) fn tune(
    p: &mut Project,
    input: &Input,
    note: Region,
    shift: i8,
    strength: f32,
) -> Result<(), &'static str> {
    if !input.matches(p) {
        return Err("Audio changed. Scan again.");
    }
    let c = &input.clip;
    let start = c.heard_source_window(&input.map).0;
    let tick = |s| {
        c.start_tick
            .saturating_add(c.tick_offset_at_source_secs(start + s, &input.map))
    };
    let (a, b) = (tick(note.start), tick(note.end));
    if a >= b || b > c.end_tick() {
        return Err("Note is too short to isolate.");
    }
    let mut id = c.id;
    if b < c.end_tick() {
        p.split_audio_clip(input.track, id, b)
            .ok_or("Cannot split end.")?;
    }
    if a > c.start_tick {
        let ids = p
            .split_audio_clip(input.track, id, a)
            .ok_or("Cannot split start.")?;
        id = *ids.last().ok_or("Cannot isolate the note.")?;
    }
    let piece = p.audio_clip_mut(input.track, id).ok_or("Missing slice.")?;
    piece.pitch_semitones = shift;
    piece.detune_cents = -note.reading.cents * strength;
    piece.stretch_mode = daw_core::StretchMode::Spectral;
    Ok(())
}

pub(super) fn adopt(
    p: &mut Project,
    input: &Input,
    bpm: f64,
    points: Vec<TempoPoint>,
) -> Result<(), &'static str> {
    if !input.matches(p)
        || input.clip.start_tick != 0
        || input.meter.denominator != 4
        || !p.tempo_points.is_empty()
        || !p.signature_points.is_empty()
        || p.tracks.iter().any(|t| {
            t.is_frozen()
                || !t.clips.is_empty()
                || t.audio_clips.iter().any(|c| c.id != input.clip.id)
        })
    {
        return Err(
            "Use one plain recording at bar 1 in a constant quarter-note meter, with no existing parts or tempo points.",
        );
    }
    p.set_tempo_map(bpm, points)?;
    Ok(())
}
