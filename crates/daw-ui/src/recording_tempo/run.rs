//! The recording to follow: the chosen clip and the clips that continue it
//! on the same track, as after a punch-in or Strip Silence.

use std::sync::Arc;

use daw_core::{AudioClip, DecodedAudio, Project, TempoMap};
use daw_engine::AudioBufferCache;
use daw_transcribe::AudioBuffer;

/// Clips this close together are one performance.
const GAP: f64 = 2.0;

#[derive(Clone)]
pub(super) struct Piece {
    pub audio: Arc<DecodedAudio>,
    path: String,
    offset: f64,
    /// Where it starts and ends, in seconds from the start of the run.
    pub start: f64,
    pub end: f64,
    pub gain: f32,
}

impl Piece {
    /// Where in its file `secs` of the run plays, as a fraction of the file.
    pub fn fraction(&self, secs: f64) -> f64 {
        (self.offset + secs - self.start) / self.audio.duration_secs().max(1e-6)
    }

    fn sample(&self, channel: &[f32], secs: f64) -> f32 {
        let at = (self.offset + secs - self.start) * f64::from(self.audio.sample_rate);
        // Whole samples come out as they are.
        let near = at.round();
        let get = |i: f64| {
            if i < 0.0 {
                0.0
            } else {
                channel.get(i as usize).copied().unwrap_or(0.0)
            }
        };
        if (at - near).abs() < 1e-3 {
            return get(near) * self.gain;
        }
        let low = at.floor();
        (get(low) + (get(low + 1.0) - get(low)) * (at - low) as f32) * self.gain
    }
}

#[derive(Clone)]
pub(super) struct Run {
    pub name: String,
    pub pieces: Vec<Piece>,
    /// Where it starts in the song, in seconds.
    pub start_secs: f64,
    pub secs: f64,
}

/// Why a clip can't be followed, or nothing when it can.
fn refusal(clip: &AudioClip, tempo: &TempoMap) -> Option<&'static str> {
    let speed =
        clip.direct_playback_rate(tempo, clip.start_tick, clip.end_tick(), clip.length_ticks);
    if clip.follow_tempo {
        Some("This clip already follows the song's tempo. Turn off its Follow Tempo first.")
    } else if clip.looped || !clip.warp_markers.is_empty() || (speed - 1.0).abs() > 1e-6 {
        Some("This clip is looped, warped or repitched. Consolidate it first, then try again.")
    } else {
        None
    }
}

impl Run {
    /// Finds the performance `clip` belongs to.
    pub fn find(
        project: &Project,
        cache: &AudioBufferCache,
        track: u64,
        clip: u64,
    ) -> Result<Self, &'static str> {
        let tempo = project.tempo_map();
        let track = project
            .track(track)
            .ok_or("Select an audio recording first.")?;
        let chosen = track
            .audio_clips
            .iter()
            .find(|c| c.id == clip)
            .ok_or("Select an audio recording first.")?;
        if let Some(reason) = refusal(chosen, &tempo) {
            return Err(reason);
        }
        if chosen.muted {
            return Err("Unmute the clip first, so its beats can be heard.");
        }
        let mut clips: Vec<&AudioClip> = track
            .audio_clips
            .iter()
            .filter(|c| !c.muted && refusal(c, &tempo).is_none())
            .collect();
        clips.sort_by_key(|c| c.start_tick);
        let span = |c: &AudioClip| {
            (
                tempo.tick_to_seconds(c.start_tick),
                tempo.tick_to_seconds(c.end_tick()),
            )
        };
        let at = clips
            .iter()
            .position(|c| c.id == clip)
            .ok_or("Select an audio recording first.")?;
        let (mut first, mut last) = (at, at);
        while first > 0 && span(clips[first]).0 - span(clips[first - 1]).1 <= GAP {
            first -= 1;
        }
        let mut end = span(clips[last]).1;
        while let Some(next) = clips.get(last + 1)
            && span(next).0 - end <= GAP
        {
            last += 1;
            end = end.max(span(next).1);
        }
        let start_secs = span(clips[first]).0;
        let mut pieces = Vec::new();
        for clip in &clips[first..=last] {
            let audio = cache
                .get_cached(std::path::Path::new(&clip.file_path))
                .cloned()
                .ok_or("The recording is missing or still loading.")?;
            let (from, to) = span(clip);
            pieces.push(Piece {
                audio,
                path: clip.file_path.clone(),
                offset: clip.offset_secs,
                start: from - start_secs,
                end: to - start_secs,
                gain: clip.gain,
            });
        }
        Ok(Self {
            name: chosen.name.clone(),
            pieces,
            start_secs,
            secs: end - start_secs,
        })
    }

    /// Whether this is the same sound as before, wherever it now is. Beats
    /// found in one then hold for the other.
    pub fn sounds_like(&self, other: &Self) -> bool {
        // A tick at the slowest tempo is about 3 ms.
        let near = |a: f64, b: f64| (a - b).abs() < 0.004;
        self.pieces.len() == other.pieces.len()
            && self.pieces.iter().zip(&other.pieces).all(|(a, b)| {
                a.path == b.path
                    && Arc::ptr_eq(&a.audio, &b.audio)
                    && near(a.offset - a.start, b.offset - b.start)
                    && near(a.start, b.start)
                    && near(a.end, b.end)
                    && a.gain == b.gain
            })
    }

    fn rate(&self) -> u32 {
        self.pieces.first().map_or(48_000, |p| p.audio.sample_rate)
    }

    fn render(&self, from: f64, secs: f64, mut put: impl FnMut(usize, f32, f32)) {
        let rate = f64::from(self.rate());
        for piece in &self.pieces {
            let first = ((piece.start - from).max(0.0) * rate).round() as usize;
            let last = ((piece.end - from).min(secs).max(0.0) * rate).round() as usize;
            let (left, right) = (piece.audio.left_slice(), piece.audio.right_slice());
            for i in first..last {
                let secs = from + i as f64 / rate;
                put(i, piece.sample(left, secs), piece.sample(right, secs));
            }
        }
    }

    /// The whole run, for finding its beats.
    pub fn listen_to(&self) -> AudioBuffer {
        let count = (self.secs * f64::from(self.rate())).round() as usize;
        let mut sides = [vec![0.0_f32; count], vec![0.0_f32; count]];
        self.render(0.0, self.secs, |i, l, r| {
            if i < count {
                sides[0][i] += l;
                sides[1][i] += r;
            }
        });
        AudioBuffer::new(self.rate(), sides.into())
    }

    /// The run from a moment on, with a click on each beat: higher where a
    /// bar starts.
    pub fn with_clicks(&self, from: f64, beats: &[(f64, bool)]) -> DecodedAudio {
        // The whole take is there to hear, but nobody listens for longer.
        const LONGEST: f64 = 600.0;
        let rate = f64::from(self.rate());
        let secs = (self.secs - from).clamp(0.0, LONGEST);
        let count = (secs * rate).round() as usize;
        let (mut left, mut right) = (vec![0.0_f32; count], vec![0.0_f32; count]);
        self.render(from, secs, |i, l, r| {
            if i < count {
                left[i] += l * 0.8;
                right[i] += r * 0.8;
            }
        });
        for &(secs, bar) in beats {
            let hz = if bar { 2_100.0 } else { 1_400.0 };
            let start = ((secs - from) * rate).round();
            if start < 0.0 {
                continue;
            }
            for k in 0..(rate * 0.035) as usize {
                let t = k as f64 / rate;
                let click = (std::f64::consts::TAU * hz * t).sin() * (-t * 130.0).exp();
                let i = start as usize + k;
                if let (Some(l), Some(r)) = (left.get_mut(i), right.get_mut(i)) {
                    *l += (click * 0.7) as f32;
                    *r += (click * 0.7) as f32;
                }
            }
        }
        DecodedAudio::from_channels(self.rate(), left, right, Vec::new())
    }
}
