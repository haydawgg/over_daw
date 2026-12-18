//! A single small score shared by the three views, the drum preview and the SMF writer.
use daw_core::{DecodedAudio, PPQ, Project};
use daw_plugins::{Drums, Kernel};

pub(super) const STEPS: usize = 16;
pub(super) const VOICES: [&str; 4] = ["Kick", "Snare", "Hi-hat", "Rim"];
pub(super) const KEYS: [u8; 4] = [36, 38, 42, 37];
pub(super) const BPM: f64 = 108.0;
pub(super) const SHIFT: i16 = 48;
const STEP: u64 = PPQ as u64 / 4;
const BAR: u64 = STEPS as u64 * STEP;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub on: bool,
    pub velocity: u8,
    pub offset: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Groove(pub [[Cell; STEPS]; 4]);

impl Default for Groove {
    fn default() -> Self {
        // VELOUR / 108: broken kick, snare backbeat, uneven hats and a rim answer.
        let velocity = [
            [117, 0, 0, 0, 0, 0, 89, 0, 114, 0, 101, 0, 0, 0, 0, 0],
            [0, 0, 0, 39, 109, 0, 0, 0, 0, 0, 0, 42, 116, 0, 0, 0],
            [102, 0, 70, 0, 88, 0, 72, 51, 99, 0, 64, 0, 82, 0, 77, 45],
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 63, 0, 0, 0, 0, 91, 0],
        ];
        let offsets = [
            [0, 0, 0, 0, 0, 0, -12, 0, 0, 0, 12, 0, 0, 0, 0, 0],
            [0, 0, 0, 8, 12, 0, 0, 0, 0, 0, 0, -8, 24, 0, 0, 0],
            [0, 0, -12, 0, 6, 0, 18, 26, 0, 0, -18, 0, 6, 0, 20, 31],
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 29, 0, 0, 0, 0, -14, 0],
        ];
        Self(std::array::from_fn(|v| {
            std::array::from_fn(|s| Cell {
                on: velocity[v][s] != 0,
                velocity: if velocity[v][s] == 0 {
                    84
                } else {
                    velocity[v][s]
                },
                offset: offsets[v][s],
            })
        }))
    }
}

impl Groove {
    pub fn toggle(&mut self, v: usize, s: usize) {
        self.0[v][s].on ^= true;
    }

    pub fn set_velocity(&mut self, voice: usize, step: usize, value: i16) {
        let c = &mut self.0[voice][step];
        c.on = true;
        c.velocity = value.clamp(1, 127) as u8;
    }

    pub fn set_offset(&mut self, voice: usize, step: usize, value: i16) {
        let c = &mut self.0[voice][step];
        if c.on {
            // No pre-roll in this one-bar SMF: never display a timing the writer can't emit.
            c.offset = value.clamp(if step == 0 { 0 } else { -SHIFT }, SHIFT);
        }
    }

    pub fn rotate(&mut self, v: usize, forward: bool) {
        if forward {
            self.0[v].rotate_right(1)
        } else {
            self.0[v].rotate_left(1)
        }
        self.0[v][0].offset = self.0[v][0].offset.max(0);
    }

    pub fn hits(&self) -> Vec<(u64, u8, u8)> {
        let mut out = Vec::new();
        for (voice, row) in self.0.iter().enumerate() {
            for (step, c) in row.iter().enumerate().filter(|(_, c)| c.on) {
                out.push((
                    (step as u64 * STEP).saturating_add_signed(c.offset.into()),
                    KEYS[voice],
                    c.velocity,
                ));
            }
        }
        out.sort_unstable();
        out
    }

    pub fn project(&self) -> Project {
        let mut p = Project {
            name: "Velour".into(),
            tracks: Vec::new(),
            ..Project::default()
        };
        p.transport.bpm = BPM;
        let track = p
            .add_track("Velour drums")
            .expect("empty demonstration project");
        let clip = p
            .add_clip(track, "Velour 01", 0, BAR)
            .expect("new instrument track");
        for (tick, pitch, velocity) in self.hits() {
            p.add_note_with_channel(track, clip, pitch, velocity, tick, STEP / 2, Some(9));
        }
        p
    }

    /// Same hit schedule as MIDI; native OverDAW Drums, not placeholder oscillator cues.
    /// Runs off the UI/audio callback; no audio input, plug-in scanning or disk.
    pub fn render(&self, rate: u32) -> DecodedAudio {
        let bar_frames = daw_core::tick_to_sample(BAR, BPM, rate) as usize;
        let len = bar_frames + rate as usize / 5;
        let (mut left, mut right) = (vec![0.0; len], vec![0.0; len]);
        let mut kit = Drums::new(rate as f32, len);
        let params = Drums::INFO
            .params
            .iter()
            .map(|p| p.default as f32)
            .collect::<Vec<_>>();
        let mut from = 0;
        for (tick, pitch, velocity) in self.hits() {
            let next = daw_core::tick_to_sample(tick, BPM, rate) as usize;
            if from != next {
                kit.render(&params, &mut left[from..next], &mut right[from..next]);
            }
            kit.note_on(pitch, f32::from(velocity) / 127.0);
            from = next;
        }
        kit.render(&params, &mut left[from..], &mut right[from..]);
        let fade = (rate as usize / 100).max(1);
        for i in 0..fade {
            let gain = (fade - 1 - i) as f32 / fade as f32;
            left[len - fade + i] *= gain;
            right[len - fade + i] *= gain;
        }
        DecodedAudio::from_channels(rate, left, right, Vec::new())
    }
}

pub fn write_new_midi(
    groove: &Groove,
    path: &std::path::Path,
) -> Result<(), daw_core::MidiFileError> {
    let bytes = daw_core::export_project_to_midi_bytes(&groove.project())?;
    Ok(daw_core::file_io::write_atomically(path, &bytes, false)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_score_roundtrips_velocity_timing_and_drum_channel() {
        let mut g = Groove::default();
        g.set_velocity(3, 2, 57);
        g.set_offset(3, 2, -27);
        g.toggle(0, 0);
        let imported = daw_core::import_midi_bytes(
            &daw_core::export_project_to_midi_bytes(&g.project()).unwrap(),
        )
        .unwrap();
        assert!((imported.bpm.unwrap() - BPM).abs() < 0.001);
        let mut notes = imported
            .tracks
            .into_iter()
            .flat_map(|t| t.notes)
            .map(|n| {
                assert_eq!(n.channel, Some(9));
                (n.start_tick, n.pitch, n.velocity)
            })
            .collect::<Vec<_>>();
        notes.sort_unstable();
        assert_eq!(notes, g.hits());
    }
    #[test]
    fn silence_bounds_rotation_and_preview_are_real() {
        let mut g = Groove::default();
        for row in &mut g.0 {
            for c in row {
                c.on = false;
            }
        }
        let silent = g.render(12_000);
        assert!(silent.left_slice().iter().all(|&x| x == 0.0));
        g.set_velocity(2, 15, 150);
        g.set_offset(2, 15, -90);
        assert_eq!(g.hits(), vec![(15 * STEP - 48, 42, 127)]);
        g.rotate(2, true);
        assert_eq!(g.hits(), vec![(0, 42, 127)]);
        g.set_offset(2, 0, 48);
        // The GM hat has a 7–10 kHz band: audition at a real output rate.
        let audio = g.render(48_000);
        let start = daw_core::tick_to_sample(48, BPM, 48_000) as usize;
        assert!(audio.left_slice()[..start].iter().all(|&v| v == 0.));
        assert!(audio.left_slice()[start..].iter().any(|v| v.abs() > 0.02));
        assert_eq!(audio.left_slice().last(), Some(&0.));
    }
    #[test]
    fn export_does_not_overwrite_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("velour.mid");
        let g = Groove::default();
        write_new_midi(&g, &path).unwrap();
        let first = std::fs::read(&path).unwrap();
        assert!(write_new_midi(&g, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), first);
    }
}
