//! A full song for screenshots: fourteen tracks in three groups with MIDI,
//! audio and a return. The starter demo is too small and tidy to show what
//! breaks on a real session (crowded rows, group members, imported audio).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use daw_core::{Project, Waveform};

use super::Scenario;
use crate::app_state::Panes;
use crate::{BottomTab, DawApp, SelectedClip};

/// Bars in the song, and where each section starts.
const BARS: u64 = 32;
const SECTIONS: [(u64, &str); 6] = [
    (0, "Intro"),
    (4, "Verse"),
    (12, "Chorus"),
    (20, "Bridge"),
    (24, "Last Chorus"),
    (30, "Outro"),
];

pub(crate) struct Band {
    pub(crate) project: Project,
    /// The grouped synth pad and its first clip.
    pub(crate) pad: (u64, u64),
    /// A grouped track that holds imported audio and nothing else. Its record
    /// input is still MIDI, as it is after dropping a file on a new track.
    pub(crate) vocal: (u64, u64),
}

/// Builds the song around one audio file at `audio`.
pub(crate) fn band(audio: &Path) -> Option<Band> {
    let mut project = crate::empty_project();
    project.transport.bpm = 100.0;
    project.tempo_points.clear();
    let bar = project.signature_map().shift_bars(0, 1);
    let first = project.tracks.first()?.id;

    let drums = project.add_group_track("Drum Bus")?;
    project.move_track(drums, 0);
    project.track_mut(first)?.name = "Kick".to_owned();
    // (name, bus, root pitch, notes per bar, sections it plays in)
    let add = |project: &mut Project,
               existing: Option<u64>,
               name: &str,
               bus: Option<u64>,
               root: u8,
               steps: u64,
               spans: &[(u64, u64)]|
     -> Option<(u64, u64)> {
        let track = match existing {
            Some(id) => id,
            None => project.add_track(name)?,
        };
        if bus.is_some() {
            project.set_output_bus(track, bus);
        }
        let mut first_clip = None;
        for &(from, to) in spans {
            let clip = project.add_clip(track, name, from * bar, (to - from) * bar)?;
            for step in 0..(to - from) * steps {
                let pitch = root + [0, 3, 7, 5, 10, 7, 3, 12][(step % 8) as usize];
                let at = step * bar / steps;
                project.add_note(
                    track,
                    clip,
                    pitch,
                    72 + (step % 4) as u8 * 12,
                    at,
                    bar / steps,
                );
            }
            first_clip.get_or_insert(clip);
        }
        Some((track, first_clip?))
    };
    let song = &mut project;
    add(
        song,
        Some(first),
        "Kick",
        Some(drums),
        36,
        4,
        &[(4, 20), (24, 30)],
    )?;
    add(
        song,
        None,
        "Snare & Clap",
        Some(drums),
        38,
        2,
        &[(4, 20), (24, 30)],
    )?;
    add(song, None, "Hats", Some(drums), 42, 8, &[(8, 20), (24, 32)])?;
    add(
        song,
        None,
        "Percussion",
        Some(drums),
        45,
        4,
        &[(12, 20), (24, 30)],
    )?;
    let (bass, _) = add(song, None, "Bass", None, 33, 4, &[(4, 20), (24, 32)])?;
    song.track_mut(bass)?.patch.waveform = Waveform::Square;

    let keys = song.add_group_track("Keys Bus")?;
    add(song, None, "Piano", Some(keys), 60, 4, &[(0, 12), (20, 24)])?;
    let pad = add(
        song,
        None,
        "Wide Pad",
        Some(keys),
        57,
        2,
        &[(12, 24), (24, 32)],
    )?;
    add(
        song,
        None,
        "Plucked Arpeggio",
        Some(keys),
        69,
        8,
        &[(4, 12), (24, 30)],
    )?;

    let vocals = song.add_group_track("Vocal Bus")?;
    let file = audio.to_string_lossy();
    let mut vocal = None;
    for (name, starts) in [
        ("Lead Vocal", &[4, 12, 24][..]),
        ("Vocal Double (wide)", &[12, 24]),
    ] {
        let track = song.add_track(name)?;
        song.set_output_bus(track, Some(vocals));
        for &start in starts {
            let clip = song.add_audio_clip(track, name, file.as_ref(), start * bar, 3 * bar)?;
            vocal.get_or_insert((track, clip));
        }
    }
    let vocal = vocal?;
    if let Some(reverb) = song.add_return_track("Plate Reverb") {
        song.track_mut(reverb)?.clap_effects =
            vec![daw_engine::clap_host::builtin_return_effect(false)];
        song.set_send_level(vocal.0, reverb, 0.3);
        song.set_send_level(pad.0, reverb, 0.2);
    }
    for (at, name) in SECTIONS {
        let id = song.add_marker(at * bar);
        song.rename_marker(id, name);
    }
    song.normalize_plugin_refs();
    debug_assert!(song.content_end_tick() <= BARS * bar);
    Some(Band {
        project,
        pad,
        vocal,
    })
}

impl DawApp {
    /// Opens the song in the view `scenario` asks for.
    pub(super) fn capture_band(&mut self, scenario: Scenario) -> Option<()> {
        let dir = std::env::var_os("OVERDAW_CAPTURE_PROJECT_DIR")
            .map_or_else(std::env::temp_dir, PathBuf::from);
        // Written once: tests open the song at the same time, and Windows
        // refuses to rewrite a file another one is reading.
        static VOCAL: OnceLock<Option<PathBuf>> = OnceLock::new();
        let path = VOCAL
            .get_or_init(|| {
                let path = dir.join("Capture Band Vocal.wav");
                let take = super::vocal_take(48_000);
                daw_engine::write_recording_wav(&path, 48_000, &take).ok()?;
                Some(path)
            })
            .clone()?;
        let band = band(&path)?;
        self.project = band.project;
        self.doc.path = Some(dir.join("Capture.json"));
        if let Ok(decoded) = daw_engine::decode_audio_file(&path) {
            self.audio_cache.insert(path, decoded);
        }
        self.timeline.pixels_per_beat = 8.0;
        let (track, clip) = if scenario == Scenario::BandAudio {
            (band.vocal.0, SelectedClip::Audio(band.vocal.1))
        } else {
            (band.pad.0, SelectedClip::Midi(band.pad.1))
        };
        self.selected_track_id = Some(track);
        self.selected_clip = Some(clip);
        self.bottom_tab = BottomTab::PianoRoll;
        match scenario {
            Scenario::BandAudio => self.media_loader.hold_loading(),
            Scenario::BandDevices => self.set_devices_under(true),
            Scenario::BandTracks => self.layout.panes = Panes::Timeline,
            Scenario::BandMixer => self.bottom_tab = BottomTab::Mixer,
            Scenario::BandPerform => {
                self.open_live_view(crate::live_views::View::Desk);
                self.enter_perform();
            }
            _ => {}
        }
        // The song that opened first left its message behind.
        self.clear_toast();
        self.sync_project_to_engine(false, None);
        if scenario == Scenario::BandPerform {
            // Part of the way through the verse.
            let bar = self.project.signature_map().shift_bars(0, 1);
            self.transport.issue_seek_tick(
                6 * bar + bar / 2,
                &mut self.project.transport,
                self.audio.engine.as_mut().map(|ch| &mut ch.cmd_tx),
            );
        }
        Some(())
    }
}
