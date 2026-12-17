//! Track-level actions: duplicating, adding returns and groups, appending
//! tracks, and mute/solo clicks.

use super::*;

impl DawApp {
    /// Copies a track (clips, notes, plug-ins) below itself and selects the copy.
    pub(crate) fn duplicate_track(&mut self, id: u64, ui_time: f64) {
        if !self.capture_track_states(&[id]) {
            return;
        }
        let name = self
            .project
            .track(id)
            .map(|t| t.name.clone())
            .unwrap_or_default();
        match self.project.duplicate_track(id) {
            Some(copy) => {
                self.sync_project_to_engine(false, None);
                self.selected_track_id = Some(copy);
                self.selected_clip = first_selected_clip(&self.project, Some(copy));
                self.set_status(format!("Duplicated “{name}”"), false, ui_time);
            }
            None => {
                let returns_full = self.project.track(id).is_some_and(Track::is_return)
                    && self.project.return_count() >= daw_core::MAX_RETURNS;
                let groups_full = self.project.track(id).is_some_and(Track::is_group)
                    && self.project.group_count() >= daw_core::MAX_GROUPS;
                let reason = if returns_full {
                    format!(
                        "the project already has {} return tracks",
                        daw_core::MAX_RETURNS
                    )
                } else if groups_full {
                    format!(
                        "the project already has {} group buses",
                        daw_core::MAX_GROUPS
                    )
                } else if self.project.tracks.len() < daw_core::MAX_TRACKS {
                    "the copy would make the project too large to save".to_owned()
                } else {
                    format!("the project already has {} tracks", daw_core::MAX_TRACKS)
                };
                self.set_status(format!("Can't duplicate: {reason}"), true, ui_time);
            }
        }
    }

    /// Adds a return track carrying a fully wet built-in reverb (or delay) and selects it.
    /// The caller records undo history.
    pub(crate) fn add_return(&mut self, delay: bool, ui_time: f64) {
        self.snapshot_clap_states_into_project();
        let base = if delay { "Delay" } else { "Reverb" };
        let taken = |name: &str| self.project.tracks.iter().any(|t| t.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base} {n}")
                }
            })
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_owned());
        match self.project.add_return_track(name.clone()) {
            Some(id) => {
                if let Some(track) = self.project.track_mut(id) {
                    track.clap_effects = vec![daw_engine::clap_host::builtin_return_effect(delay)];
                }
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.set_status(
                    format!("Added return “{name}”: raise a track's send to feed it"),
                    false,
                    ui_time,
                );
            }
            None => self.set_status(
                format!(
                    "Can't add a return: the limit is {} returns and {} tracks",
                    daw_core::MAX_RETURNS,
                    daw_core::MAX_TRACKS
                ),
                true,
                ui_time,
            ),
        }
    }

    /// Adds a group (submix) bus track and selects it. The caller records undo history.
    pub(crate) fn add_group(&mut self, ui_time: f64) {
        let base = "Group";
        let taken = |name: &str| self.project.tracks.iter().any(|t| t.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base} {n}")
                }
            })
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_owned());
        match self.project.add_group_track(name.clone()) {
            Some(id) => {
                self.sync_project_to_engine(false, Some(ui_time));
                self.selected_track_id = Some(id);
                self.selected_clip = None;
                self.set_status(
                    format!("Added group “{name}”: route tracks into it with their Output menu"),
                    false,
                    ui_time,
                );
            }
            None => self.set_status(
                format!(
                    "Can't add a group: the limit is {} groups and {} tracks",
                    daw_core::MAX_GROUPS,
                    daw_core::MAX_TRACKS
                ),
                true,
                ui_time,
            ),
        }
    }
}

/// Appends a track named after its position and returns its id with the engine command
/// that registers it.
pub(crate) fn append_track(project: &mut Project) -> (u64, Command) {
    let idx = project.tracks.len() + 1;
    let id = project.add_track(format!("Track {idx}")).unwrap();
    let t = project.track(id).expect("track was just added");
    let cmd = Command::UpsertTrack {
        frozen: false,
        track_id: t.id,
        patch: t.patch,
        volume: t.volume,
        pan: t.pan,
        muted: t.muted,
        solo: t.solo,
        filter: t.filter,
    };
    (id, cmd)
}

/// Mute button: toggles `track_id`; with Alt, unmutes every track.
pub(crate) fn click_mute(project: &mut Project, track_id: u64, alt: bool) -> Vec<Command> {
    let mut cmds = Vec::new();
    for t in &mut project.tracks {
        let muted = if alt {
            false
        } else if t.id == track_id {
            !t.muted
        } else {
            continue;
        };
        if t.muted != muted {
            t.muted = muted;
            cmds.push(Command::SetTrackMute {
                track_id: t.id,
                muted,
            });
        }
    }
    cmds
}

/// Solo button: toggles `track_id`; with Alt, solos only this track (or clears every
/// solo when it already was the only one).
pub(crate) fn click_solo(project: &mut Project, track_id: u64, alt: bool) -> Vec<Command> {
    // Return tracks are never soloed (the engine ignores it there).
    let only_this = project
        .tracks
        .iter()
        .filter(|t| !t.is_return())
        .all(|t| t.solo == (t.id == track_id));
    let mut cmds = Vec::new();
    for t in project.tracks.iter_mut().filter(|t| !t.is_return()) {
        let solo = if alt {
            t.id == track_id && !only_this
        } else if t.id == track_id {
            !t.solo
        } else {
            continue;
        };
        if t.solo != solo {
            t.solo = solo;
            cmds.push(Command::SetTrackSolo {
                track_id: t.id,
                solo,
            });
        }
    }
    cmds
}
