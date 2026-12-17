//! Ready-made projects: the demo song (File > Open Demo) and the start
//! screen's starting points.
//!
//! The demo builds on [`daw_core::Project::demo_4bar`] (which tests rely on
//! staying small) and adds a drum beat, a bass line and a reverb return, so a
//! first look shows the step sequencer, several instruments, sends and the mixer.

use daw_core::{
    AdsrParams, BUILTIN_CLAP_BUNDLE, ClapPluginConfig, Project, TrackInputSource, Waveform,
    steps::Hit,
};

/// A start-screen starting point. Each is an ordinary project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Starter {
    /// Drums with a step pattern, a bass line and a reverb return, looped.
    Beat,
    /// Keys, bass, drums and a lead with Intro, Verse and Chorus markers.
    Song,
    /// One armed audio track on the first input pair.
    Record,
}

impl Starter {
    pub(crate) const ALL: [Self; 3] = [Self::Beat, Self::Song, Self::Record];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Beat => "Make a beat",
            Self::Song => "Sketch a song",
            Self::Record => "Record audio",
        }
    }

    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Beat => "92 BPM · 4 bars looped",
            Self::Song => "120 BPM · Intro, Verse, Chorus",
            Self::Record => "Armed on configured input",
        }
    }

    pub(crate) fn summary(self) -> &'static str {
        match self {
            Self::Beat => {
                "Drums with a step pattern, a bass line and a reverb return. Start playback and program the beat."
            }
            Self::Song => {
                "Chords on keys, a drum beat from the verse, and empty bass and lead tracks, with section markers laid out."
            }
            Self::Record => {
                "An armed audio track on your configured input. Check the level, then start recording."
            }
        }
    }

    pub(crate) fn project(self) -> Project {
        match self {
            Self::Beat => starter_beat(),
            Self::Song => starter_song(),
            Self::Record => starter_recording(),
        }
    }
}

/// An empty "Untitled" project at `bpm` whose one track is named `first`.
fn base(first: &str, bpm: f64) -> (Project, u64, u64) {
    let mut project = crate::empty_project();
    project.transport.bpm = bpm;
    project.tempo_points.clear();
    let bar = project.signature_map().shift_bars(0, 1);
    let id = project.tracks[0].id;
    project.tracks[0].name = first.to_owned();
    (project, id, bar)
}

/// Turns `track` into a Drums track with a looped step pattern at `start`
/// covering `bars` bars. Lanes follow `steps::PITCHES`: kick, snare, closed hat.
fn add_beat(project: &mut Project, track: u64, start: u64, bars: u64, kicks: &[u8]) {
    if let Some(t) = project.track_mut(track) {
        t.clap_instrument = Some(ClapPluginConfig {
            bundle_path: BUILTIN_CLAP_BUNDLE.into(),
            plugin_id: daw_plugins::DRUMS_ID.into(),
            plugin_name: "Drums".into(),
            ..Default::default()
        });
    }
    project.normalize_plugin_refs();
    let bar = project.signature_map().shift_bars(0, 1);
    if let Some(clip) = project.add_pattern(track, start)
        && let Some(mut pattern) = project
            .clip(track, clip)
            .and_then(|clip| clip.pattern.as_deref().cloned())
    {
        let hit = |velocity| {
            Some(Hit {
                velocity,
                ..Hit::default()
            })
        };
        for &step in kicks {
            pattern.set(0, 0, step, hit(110));
        }
        for step in [4, 12] {
            pattern.set(0, 1, step, hit(100));
        }
        for step in (0..16).step_by(2) {
            pattern.set(0, 2, step, hit(if step % 4 == 0 { 84 } else { 64 }));
        }
        project.update_pattern(track, clip, pattern);
        if bars > 1 && project.set_clip_looped(track, clip, true) {
            project.resize_clip(track, clip, bars * bar);
        }
    }
}

/// A reverb return fed by `sends` (track, level).
fn add_reverb(project: &mut Project, sends: &[(u64, f32)]) {
    if let Some(reverb) = project.add_return_track("Reverb") {
        if let Some(track) = project.track_mut(reverb) {
            track.clap_effects = vec![daw_engine::clap_host::builtin_return_effect(false)];
        }
        for &(track, level) in sends {
            project.set_send_level(track, reverb, level);
        }
    }
}

fn starter_beat() -> Project {
    let (mut project, drums, bar) = base("Drums", 92.0);
    add_beat(&mut project, drums, 0, 4, &[0, 7, 10]);
    if let Some(bass) = project.add_track("Bass")
        && let Some(clip) = project.add_clip(bass, "Bass Line", 0, 4 * bar)
    {
        if let Some(track) = project.track_mut(bass) {
            track.patch.waveform = Waveform::Square;
        }
        // A, A, F, G: roots on the kicks of the beat above.
        let sixteenth = bar / 16;
        for (index, root) in [33, 33, 29, 31].into_iter().enumerate() {
            let from = index as u64 * bar;
            for (step, len) in [(0, 6), (7, 3), (10, 4)] {
                project.add_note(
                    bass,
                    clip,
                    root,
                    100,
                    from + step * sixteenth,
                    len * sixteenth,
                );
            }
        }
    }
    add_reverb(&mut project, &[(drums, 0.12)]);
    let region = &mut project.transport.loop_region;
    region.enabled = true;
    region.start_tick = 0;
    region.end_tick = 4 * bar;
    project.normalize_plugin_refs();
    project
}

fn starter_song() -> Project {
    let (mut project, keys, bar) = base("Keys", 120.0);
    if let Some(track) = project.track_mut(keys) {
        track.patch.waveform = Waveform::Sine;
        track.patch.adsr = AdsrParams {
            attack_secs: 0.04,
            release_secs: 0.6,
            ..track.patch.adsr
        };
    }
    if let Some(clip) = project.add_clip(keys, "Chords", 0, 20 * bar) {
        // Am, F, C, G, one bar each, through Intro, Verse and Chorus.
        let chords: [&[u8]; 4] = [&[57, 60, 64], &[53, 57, 60], &[55, 60, 64], &[55, 59, 62]];
        for index in 0..20u64 {
            for &pitch in chords[(index % 4) as usize] {
                project.add_note(keys, clip, pitch, 84, index * bar, bar);
            }
        }
    }
    project.add_track("Bass");
    if let Some(drums) = project.add_track("Drums") {
        add_beat(&mut project, drums, 4 * bar, 16, &[0, 8, 10]);
    }
    let lead = project.add_track("Lead");
    let sends: Vec<_> = [(Some(keys), 0.25), (lead, 0.3)]
        .into_iter()
        .filter_map(|(track, level)| Some((track?, level)))
        .collect();
    add_reverb(&mut project, &sends);
    for (bars, name) in [(0, "Intro"), (4, "Verse"), (12, "Chorus")] {
        let id = project.add_marker(bars * bar);
        project.rename_marker(id, name);
    }
    project.normalize_plugin_refs();
    project
}

fn starter_recording() -> Project {
    let (mut project, audio, _) = base("Audio 1", 120.0);
    if let Some(track) = project.track_mut(audio) {
        track.input_source = TrackInputSource::AudioStereo(0);
        track.armed = true;
    }
    project
}

/// The four-bar groove with drums, bass and a reverb return.
pub(crate) fn starter_demo() -> Project {
    let mut project = Project::demo_4bar();
    let meter = project.signature_map();
    let bar = meter.shift_bars(0, 1);
    let lead = project.tracks.first().map(|track| track.id);
    let lead_notes = project
        .tracks
        .first()
        .and_then(|track| track.clips.first())
        .map(|clip| (clip.start_tick, clip.notes.clone()))
        .unwrap_or_default();

    if let Some(drums) = project.add_track("Drums") {
        if let Some(track) = project.track_mut(drums) {
            track.clap_instrument = Some(ClapPluginConfig {
                bundle_path: BUILTIN_CLAP_BUNDLE.into(),
                plugin_id: daw_plugins::DRUMS_ID.into(),
                plugin_name: "Drums".into(),
                ..Default::default()
            });
        }
        project.normalize_plugin_refs();
        if let Some(clip) = project.add_pattern(drums, 0)
            && let Some(mut pattern) = project
                .clip(drums, clip)
                .and_then(|clip| clip.pattern.as_deref().cloned())
        {
            let hit = |velocity| {
                Some(Hit {
                    velocity,
                    ..Hit::default()
                })
            };
            // Lanes follow `steps::PITCHES`: kick, snare, closed hat.
            for step in [0, 6, 8] {
                pattern.set(0, 0, step, hit(110));
            }
            for step in [4, 12] {
                pattern.set(0, 1, step, hit(100));
            }
            for step in (0..16).step_by(2) {
                pattern.set(0, 2, step, hit(if step % 4 == 0 { 84 } else { 64 }));
            }
            project.update_pattern(drums, clip, pattern);
            if project.set_clip_looped(drums, clip, true) {
                project.resize_clip(drums, clip, 4 * bar);
            }
        }
    }

    if let Some(bass) = project.add_track("Bass")
        && let Some(clip) = project.add_clip(bass, "Bass Line", 0, 4 * bar)
    {
        // Follow the lead: an octave below its lowest note in each bar, on
        // eighth notes with a rest before the next bar.
        let eighth = bar / 8;
        for index in 0..4 {
            let (from, to) = (index * bar, (index + 1) * bar);
            let root = lead_notes
                .1
                .iter()
                .filter(|note| {
                    let at = lead_notes.0 + note.start_tick;
                    from <= at && at < to
                })
                .map(|note| note.pitch)
                .min()
                .map_or(36, |pitch| pitch.saturating_sub(12).max(28));
            for step in [0, 2, 3, 4, 6] {
                project.add_note(bass, clip, root, 100, from + step * eighth, eighth);
            }
        }
    }

    if let Some(reverb) = project.add_return_track("Reverb") {
        if let Some(track) = project.track_mut(reverb) {
            track.clap_effects = vec![daw_engine::clap_host::builtin_return_effect(false)];
        }
        if let Some(lead) = lead {
            project.set_send_level(lead, reverb, 0.3);
        }
    }
    project.normalize_plugin_refs();
    project
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starters_build_what_their_cards_describe() {
        let beat = Starter::Beat.project();
        assert_eq!(
            beat.tracks[0].name, "Drums",
            "the beat opens on its pattern"
        );
        assert!(beat.tracks[0].clips[0].pattern.is_some());
        assert!(beat.transport.loop_region.enabled);
        assert_eq!(beat.transport.bpm, 92.0);
        assert!(
            beat.tracks
                .iter()
                .any(|t| t.name == "Bass" && !t.clips[0].notes.is_empty())
        );
        assert!(beat.tracks.iter().any(|t| t.is_return()));

        let song = Starter::Song.project();
        let names: Vec<_> = song.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Keys", "Bass", "Drums", "Lead", "Reverb"]);
        let markers: Vec<_> = song.markers.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(markers, ["Intro", "Verse", "Chorus"]);
        assert_eq!(song.tracks[0].clips[0].notes.len(), 60);
        assert!(!song.transport.loop_region.enabled);

        let record = Starter::Record.project();
        assert_eq!(record.tracks.len(), 1);
        assert!(record.tracks[0].armed);
        assert_eq!(
            record.tracks[0].input_source,
            TrackInputSource::AudioStereo(0)
        );
        assert!(record.tracks[0].clips.is_empty());
    }

    #[test]
    fn starter_demo_has_drums_bass_and_a_fed_reverb_return() {
        let project = starter_demo();
        let names: Vec<_> = project.tracks.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"Drums") && names.contains(&"Bass") && names.contains(&"Reverb"));
        let drums = project.tracks.iter().find(|t| t.name == "Drums").unwrap();
        let pattern = drums.clips.iter().find(|c| c.pattern.is_some()).unwrap();
        assert!(!pattern.notes.is_empty(), "the beat has hits");
        assert!(pattern.looped);
        let bass = project.tracks.iter().find(|t| t.name == "Bass").unwrap();
        assert_eq!(bass.clips[0].notes.len(), 20);
        let reverb = project.tracks.iter().find(|t| t.name == "Reverb").unwrap();
        assert!(reverb.is_return());
        assert!(
            project.tracks[0].sends.iter().any(|s| s.level > 0.0),
            "the lead feeds the reverb"
        );
    }
}
