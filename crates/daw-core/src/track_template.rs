//! Track templates: a track's sound (instrument, insert chain with plug-in
//! state, built-in synth patch, note FX, modulators and mix settings) saved
//! without its timeline content, so it can be added to any project.
//!
//! Templates drop everything that is arrangement-specific or names another
//! track of the source project: clips, takes, freeze renders, automation,
//! sends, bus assignment and sidechain sources. Plug-in `uid`s are kept:
//! they only need to be unique within the track's own chain, which a
//! template preserves (see `plugin_refs`).

use serde::{Deserialize, Serialize};

use crate::model::{AutomationLane, MAX_GROUPS, MAX_RETURNS, MAX_TRACKS, Project, Track};

/// Current track-template file format. Newer files are rejected so they
/// cannot be misread by an older OverDAW.
pub const TRACK_TEMPLATE_FORMAT: u32 = 1;

/// A saved track template (`*.overdaw-track.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackTemplate {
    pub format: u32,
    pub track: Track,
}

/// Why a template could not be added to a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackTemplateError {
    /// The project is at [`MAX_TRACKS`] (or the return/group limit).
    LimitReached(&'static str),
    /// The template file is from a newer OverDAW.
    NewerFormat(u32),
    /// The template does not survive the project's load validation.
    Invalid(String),
}

impl std::fmt::Display for TrackTemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LimitReached(what) => {
                write!(f, "the project already has the maximum number of {what}")
            }
            Self::NewerFormat(format) => write!(
                f,
                "the template needs a newer version of OverDAW (format {format}, current {TRACK_TEMPLATE_FORMAT})"
            ),
            Self::Invalid(reason) => write!(f, "the template is invalid: {reason}"),
        }
    }
}

impl std::error::Error for TrackTemplateError {}

impl TrackTemplate {
    /// Serializes the template as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    /// Parses a template file. Content is validated when it is added to a
    /// project ([`Project::add_track_from_template`]).
    pub fn from_json(json: &str) -> Result<Self, String> {
        let template: Self = serde_json::from_str(json).map_err(|err| err.to_string())?;
        if template.format > TRACK_TEMPLATE_FORMAT {
            return Err(TrackTemplateError::NewerFormat(template.format).to_string());
        }
        Ok(template)
    }
}

/// Removes everything a template does not carry (see the module docs).
fn strip_for_template(track: &mut Track) {
    track.id = 0;
    track.armed = false;
    track.solo = false;
    track.muted = false;
    track.clips.clear();
    track.audio_clips.clear();
    track.frozen = None;
    track.output_bus = None;
    track.hardware_output = None;
    track.automation_mode = None;
    track.edit_group = 0;
    track.folder.clear();
    track.sends.clear();
    track.send_automation.clear();
    track.volume_automation = AutomationLane::default();
    track.pan_automation = AutomationLane::default();
    track.param_automation.clear();
    for plugin in track
        .clap_instrument
        .iter_mut()
        .chain(track.clap_effects.iter_mut())
    {
        plugin.sidechain_track_id = None;
    }
    // An EnvFollower source names a track in the *source* project; in a
    // template it would point at an arbitrary track. Detach it to the
    // explicit self-follow (`None`) the user can then repoint deliberately.
    for modulator in &mut track.modulators {
        if let crate::ModSource::EnvFollower {
            source_track_id, ..
        } = &mut modulator.source
        {
            *source_track_id = None;
        }
    }
}

impl Project {
    /// Captures `track_id` as a template (see the module docs for what is
    /// kept). Callers should fold live plug-in state into the project first
    /// so `state_blob`s are current.
    #[must_use]
    pub fn track_template(&self, track_id: u64) -> Option<TrackTemplate> {
        let mut track = Track::clone(self.track(track_id)?);
        strip_for_template(&mut track);
        Some(TrackTemplate {
            format: TRACK_TEMPLATE_FORMAT,
            track,
        })
    }

    /// Adds `template` as a new track after `after` (or at the end) and
    /// returns its id. The result goes through the same sanitization and
    /// loop-budget validation as a loaded project file, so a hand-edited or
    /// corrupt template can never put the project in an invalid state; on
    /// any error the project is left unchanged.
    pub fn add_track_from_template(
        &mut self,
        template: &TrackTemplate,
        after: Option<u64>,
    ) -> Result<u64, TrackTemplateError> {
        if template.format > TRACK_TEMPLATE_FORMAT {
            return Err(TrackTemplateError::NewerFormat(template.format));
        }
        if self.tracks.len() >= MAX_TRACKS {
            return Err(TrackTemplateError::LimitReached("tracks"));
        }
        if template.track.is_return() && self.return_count() >= MAX_RETURNS {
            return Err(TrackTemplateError::LimitReached("return tracks"));
        }
        if template.track.is_group() && self.group_count() >= MAX_GROUPS {
            return Err(TrackTemplateError::LimitReached("group tracks"));
        }
        // Re-apply the template rules: a hand-edited file may carry content
        // or cross-track references that mean nothing in this project.
        let mut track = template.track.clone();
        strip_for_template(&mut track);
        let original_tracks = self.tracks.clone();
        let mut candidate = self.clone();
        track.id = candidate.allocate_id();
        let id = track.id;
        let index = after
            .and_then(|after| candidate.tracks.iter().position(|t| t.id == after))
            .map_or(candidate.tracks.len(), |pos| pos + 1);
        candidate.tracks.insert(index, track.into());
        let was_playing = candidate.transport.playing;
        let (mut candidate, _notes) = candidate.sanitized_with_report();
        // Sanitization stops transport for a freshly loaded file; inserting
        // a template into a playing project must not stop playback.
        candidate.transport.playing = was_playing;
        // Sanitizing a whole project would deep-clone every track. Untouched
        // tracks still equal their original value, so put the shared Arc
        // back: undo snapshots and the caller's project keep sharing them.
        for original in &original_tracks {
            if let Some(pos) = candidate.tracks.iter().position(|t| t.id == original.id)
                && *candidate.tracks[pos] == **original
            {
                candidate.tracks[pos] = original.clone();
            }
        }
        // Only this edit's growth may fail: an already over-budget project
        // (e.g. an over-budget recovery snapshot) must still accept a track.
        candidate
            .edit_budget_error(self)
            .map_err(TrackTemplateError::Invalid)?;
        if candidate.track(id).is_none() {
            return Err(TrackTemplateError::Invalid(
                "the track was rejected during validation".to_owned(),
            ));
        }
        candidate.normalize_plugin_refs();
        *self = candidate;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ClapPluginConfig, LfoShape, ModSource, ModTarget, TrackModulator, TrackSend,
    };

    fn project_with_rich_track() -> (Project, u64, u64) {
        let mut project = Project::demo_4bar();
        let source = project.tracks[0].id;
        let other = project.add_track("Kick").unwrap();
        let ret = project.add_return_track("Verb").unwrap();
        let track = project.track_mut(source).unwrap();
        track.name = "Lead".to_owned();
        track.volume = 0.7;
        track.pan = -0.25;
        track.color = Some(3);
        track.stereo_width = 1.4;
        track.clap_effects = vec![ClapPluginConfig {
            bundle_path: "C:/CLAP/Comp.clap".to_owned(),
            plugin_id: "com.example.comp".to_owned(),
            plugin_name: "Comp".to_owned(),
            state_blob: std::sync::Arc::from(vec![1_u8, 2, 3]),
            sidechain_track_id: Some(other),
            ..Default::default()
        }];
        track.sends = vec![TrackSend {
            return_id: ret,
            level: 0.5,
            pre_fader: false,
        }];
        track.hardware_output = Some(1);
        track.armed = true;
        track.volume_automation.enabled = true;
        project.normalize_plugin_refs();
        let uid = project.track(source).unwrap().clap_effects[0].uid;
        project.track_mut(source).unwrap().modulators = vec![TrackModulator {
            source: ModSource::Lfo {
                shape: LfoShape::Sine,
                rate_hz: 2.0,
                sync_beats: None,
                phase: 0.0,
            },
            targets: vec![ModTarget {
                slot: 1,
                param_id: 4,
                depth: 0.5,
                plugin_uid: uid,
            }],
        }];
        (project, source, other)
    }

    #[test]
    fn template_keeps_the_sound_and_drops_arrangement_and_routing() {
        let (project, source, _) = project_with_rich_track();
        assert!(
            !project.track(source).unwrap().clips.is_empty(),
            "demo has clips"
        );
        let template = project.track_template(source).unwrap();
        let track = &template.track;
        assert_eq!(track.name, "Lead");
        assert_eq!(track.volume, 0.7);
        assert_eq!(track.color, Some(3));
        assert_eq!(&*track.clap_effects[0].state_blob, &[1, 2, 3]);
        assert!(track.clips.is_empty() && track.audio_clips.is_empty());
        assert!(
            track.sends.is_empty() && track.output_bus.is_none() && track.hardware_output.is_none()
        );
        assert_eq!(track.clap_effects[0].sidechain_track_id, None);
        assert!(!track.armed && !track.volume_automation.enabled);
        assert_eq!(track.modulators[0].targets.len(), 1, "modulator kept");
    }

    #[test]
    fn template_round_trips_through_json_into_another_project() {
        let (project, source, _) = project_with_rich_track();
        let json = project
            .track_template(source)
            .unwrap()
            .to_json_pretty()
            .unwrap();
        let template = TrackTemplate::from_json(&json).unwrap();

        let mut target = Project::demo_4bar();
        let first = target.tracks[0].id;
        let before = target.tracks.len();
        let id = target
            .add_track_from_template(&template, Some(first))
            .unwrap();
        assert_eq!(target.tracks.len(), before + 1);
        assert_eq!(target.tracks[1].id, id, "inserted after the anchor track");
        let added = target.track(id).unwrap();
        assert_eq!(added.name, "Lead");
        assert_eq!(&*added.clap_effects[0].state_blob, &[1, 2, 3]);
        let uid = added.clap_effects[0].uid;
        assert_ne!(uid, 0);
        assert_eq!(
            added.modulators[0].targets[0].plugin_uid, uid,
            "modulator still targets the template's insert"
        );
        // Adding it twice yields distinct tracks.
        let second = target.add_track_from_template(&template, None).unwrap();
        assert_ne!(second, id);
        assert_eq!(target.tracks.last().unwrap().id, second);
    }

    #[test]
    fn hand_edited_template_content_is_stripped_and_sanitized() {
        let (project, source, _) = project_with_rich_track();
        let mut template = project.track_template(source).unwrap();
        // Smuggle in clips, routing to a foreign id and a non-finite value.
        template.track.clips = project.track(source).unwrap().clips.clone();
        template.track.output_bus = Some(987_654);
        template.track.volume = f32::NAN;
        let mut target = Project::demo_4bar();
        let id = target.add_track_from_template(&template, None).unwrap();
        let added = target.track(id).unwrap();
        assert!(added.clips.is_empty());
        assert_eq!(added.output_bus, None);
        assert!(added.volume.is_finite());
    }

    #[test]
    fn adding_a_template_keeps_untouched_tracks_shared() {
        // Audit #29a: sanitizing the whole candidate deep-cloned every track,
        // breaking undo-snapshot sharing for unrelated edits.
        let (project, source, _) = project_with_rich_track();
        let template = project.track_template(source).unwrap();
        let mut target = Project::demo_4bar();
        let before: Vec<crate::Shared<Track>> = target.tracks.clone();
        target
            .add_track_from_template(&template, Some(target.tracks[0].id))
            .unwrap();
        for original in &before {
            let now = target
                .tracks
                .iter()
                .find(|t| t.id == original.id)
                .expect("original track survives");
            assert!(
                crate::Shared::ptr_eq(original, now),
                "track {} was deep-cloned",
                original.id
            );
        }
    }

    #[test]
    fn template_insertion_into_an_over_budget_project_succeeds() {
        // Audit #29a: the insertion checked the whole project budget instead
        // of only the edit's growth, so an over-budget recovery project
        // could never accept a template.
        let (project, source, _) = project_with_rich_track();
        let template = project.track_template(source).unwrap();
        let mut target = Project::demo_4bar();
        let track = target.tracks[0].id;
        let extreme = target.add_clip(track, "Extreme", 0, u64::MAX).unwrap();
        target.add_note(track, extreme, 60, 100, 0, 1).unwrap();
        {
            let clip = target.clip_mut(track, extreme).unwrap();
            clip.looped = true;
            clip.loop_length_ticks = Some(1);
        }
        assert!(target.validate_loop_budgets().is_err());
        let id = target
            .add_track_from_template(&template, Some(track))
            .expect("template edits only grow from an already over-budget base");
        assert!(target.track(id).is_some());
    }

    #[test]
    fn template_limits_and_newer_formats_leave_the_project_unchanged() {
        let (project, source, _) = project_with_rich_track();
        let mut template = project.track_template(source).unwrap();
        template.format = TRACK_TEMPLATE_FORMAT + 1;
        let mut target = Project::demo_4bar();
        let snapshot = target.clone();
        assert_eq!(
            target.add_track_from_template(&template, None),
            Err(TrackTemplateError::NewerFormat(TRACK_TEMPLATE_FORMAT + 1))
        );
        assert!(TrackTemplate::from_json(&template.to_json_pretty().unwrap()).is_err());
        template.format = TRACK_TEMPLATE_FORMAT;
        while target.tracks.len() < MAX_TRACKS {
            target.add_track("Filler").unwrap();
        }
        let full = target.clone();
        assert_eq!(
            target.add_track_from_template(&template, None),
            Err(TrackTemplateError::LimitReached("tracks"))
        );
        assert_eq!(target, full);
        assert_ne!(snapshot, full);
    }
}
