//! The starter demo opened from the empty project and File > Open Demo.
//!
//! It builds on [`daw_core::Project::demo_4bar`] (which tests rely on staying
//! small) and adds a drum beat, a bass line and a reverb return, so a first
//! look shows the step sequencer, several instruments, sends and the mixer.

use daw_core::{BUILTIN_CLAP_BUNDLE, ClapPluginConfig, Project, steps::Hit};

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
