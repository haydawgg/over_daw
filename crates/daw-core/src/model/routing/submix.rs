//! Insert a unity-gain group into a set of parallel output paths.

use super::*;

/// The existing destination preserved when inserting a submix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmixOutput {
    Master,
    Bus(u64),
    Hardware(u8),
}

impl SubmixOutput {
    #[must_use]
    pub fn of(track: &Track) -> Self {
        if let Some(pair) = track.hardware_output {
            Self::Hardware(pair)
        } else if let Some(bus) = track.output_bus {
            Self::Bus(bus)
        } else {
            Self::Master
        }
    }
}

/// A submix is all-or-nothing. A failed preflight leaves routing and IDs alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmixError {
    PickChannels,
    MissingChannel,
    DifferentOutputs,
    InvalidOutput,
    TrackLimit,
    GroupLimit,
    EmptyName,
}

impl Project {
    /// Find the one output that an inserted group must preserve. This is also
    /// the read-only preflight for the mixer before it offers to create one.
    pub fn submix_output(&self, sources: &[u64]) -> Result<SubmixOutput, SubmixError> {
        if sources.len() < 2 {
            return Err(SubmixError::PickChannels);
        }
        if self.tracks.len() >= MAX_TRACKS {
            return Err(SubmixError::TrackLimit);
        }
        if self.group_count() >= MAX_GROUPS {
            return Err(SubmixError::GroupLimit);
        }

        let mut seen = HashSet::with_capacity(sources.len().min(MAX_TRACKS));
        let mut common = None;
        for &id in sources {
            let track = self.track(id).ok_or(SubmixError::MissingChannel)?;
            if !seen.insert(id) {
                return Err(SubmixError::PickChannels);
            }
            let output = SubmixOutput::of(track);
            if common.is_some_and(|previous| previous != output) {
                return Err(SubmixError::DifferentOutputs);
            }
            common = Some(output);
        }

        // Replacing source -> output with source -> new group -> output
        // introduces no route back to a source in a valid graph. Validate
        // anyway because this also accepts projects constructed by callers.
        let output = common.ok_or(SubmixError::PickChannels)?;
        match output {
            SubmixOutput::Master => {}
            SubmixOutput::Bus(bus) => {
                if !self
                    .track(bus)
                    .is_some_and(|t| t.is_group() || t.is_return())
                    || sources.iter().any(|&id| self.routing_reaches(bus, id))
                {
                    return Err(SubmixError::InvalidOutput);
                }
            }
            SubmixOutput::Hardware(pair) if usize::from(pair) >= MAX_OUTPUT_PAIRS => {
                return Err(SubmixError::InvalidOutput);
            }
            SubmixOutput::Hardware(_) => {}
        }
        Ok(output)
    }

    /// Insert a new stereo group without reordering sources or changing their
    /// sends, sidechains, faders, automation or clip data. Its output goes to
    /// the same bus or hardware pair, not necessarily to Master.
    pub fn add_submix(&mut self, name: &str, sources: &[u64]) -> Result<u64, SubmixError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(SubmixError::EmptyName);
        }
        let output = self.submix_output(sources)?;
        let mut next = self.clone();
        let group = next.add_group_track(name).ok_or(SubmixError::GroupLimit)?;
        let routed = match output {
            SubmixOutput::Master => true,
            SubmixOutput::Bus(bus) => next.set_output_bus(group, Some(bus)),
            SubmixOutput::Hardware(pair) => next.set_hardware_output(group, Some(pair)),
        };
        if !routed
            || !sources
                .iter()
                .all(|&source| next.set_output_bus(source, Some(group)))
        {
            return Err(SubmixError::InvalidOutput);
        }
        *self = next;
        Ok(group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_under_existing_bus_without_reordering_or_altering_other_track_data() {
        let mut project = Project::default();
        let a = project.add_track("Keys").unwrap();
        let other = project.add_track("Lead").unwrap();
        let b = project.add_track("Bass").unwrap();
        let parent = project.add_group_track("All instruments").unwrap();
        let return_id = project.add_return_track("Verb").unwrap();
        assert!(project.set_output_bus(a, Some(parent)));
        assert!(project.set_output_bus(b, Some(parent)));
        assert!(project.set_send_level(a, return_id, 0.4));
        assert!(project.set_send_pre_fader(a, return_id, true));
        project.track_mut(a).unwrap().volume = 0.75;
        project.track_mut(b).unwrap().pan = -0.3;
        let before = project.clone();

        assert_eq!(
            project.submix_output(&[b, a]),
            Ok(SubmixOutput::Bus(parent))
        );
        let group = project.add_submix("  Rhythm  ", &[b, a]).unwrap();
        let submix = project.track(group).unwrap();
        assert!(submix.is_group());
        assert_eq!(submix.volume, 1.0);
        assert_eq!(submix.pan, 0.0);
        assert_eq!(submix.name, "Rhythm");
        assert_eq!(project.tracks.last().unwrap().id, group);
        assert_eq!(submix.output_bus, Some(parent));
        for (actual, original) in project.tracks.iter().zip(&before.tracks) {
            let mut expected = (**original).clone();
            if [a, b].contains(&original.id) {
                expected.output_bus = Some(group);
            }
            assert_eq!(**actual, expected);
        }
        assert_eq!(project.track(other), before.track(other));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("submix.overdaw");
        project.save_to_file(&path).unwrap();
        let loaded = Project::load_from_file(&path).unwrap();
        assert_eq!(loaded.track(group).unwrap().output_bus, Some(parent));
        assert_eq!(loaded.track(a).unwrap().output_bus, Some(group));
        assert_eq!(loaded.track(b).unwrap().output_bus, Some(group));
        assert_eq!(
            loaded.track(a).unwrap().sends,
            project.track(a).unwrap().sends
        );
    }

    #[test]
    fn moves_shared_direct_pair_to_group_not_master() {
        let mut project = Project::default();
        let a = project.add_track("A").unwrap();
        let b = project.add_track("B").unwrap();
        assert!(project.set_hardware_output(a, Some(2)));
        assert!(project.set_hardware_output(b, Some(2)));
        let group = project.add_submix("Cue", &[a, b]).unwrap();
        assert_eq!(project.track(a).unwrap().hardware_output, None);
        assert_eq!(project.track(b).unwrap().hardware_output, None);
        assert_eq!(project.track(group).unwrap().hardware_output, Some(2));
        assert_eq!(project.track(group).unwrap().output_bus, None);
    }

    #[test]
    fn rejects_mixed_duplicate_missing_and_invalid_sources_atomically() {
        let mut project = Project::default();
        let a = project.add_track("A").unwrap();
        let b = project.add_track("B").unwrap();
        assert!(project.set_hardware_output(b, Some(0)));
        let before = project.clone();
        for (name, tracks, error) in [
            ("Cue", vec![a], SubmixError::PickChannels),
            ("Cue", vec![a, a], SubmixError::PickChannels),
            ("Cue", vec![a, b], SubmixError::DifferentOutputs),
            ("Cue", vec![a, MASTER_BUS_ID], SubmixError::MissingChannel),
            ("  ", vec![a, b], SubmixError::EmptyName),
        ] {
            assert_eq!(project.add_submix(name, &tracks), Err(error));
            assert_eq!(project, before);
        }

        // A corrupt existing loop must not be rewritten by this operation.
        let parent = project.add_group_track("Parent").unwrap();
        assert!(project.set_output_bus(a, Some(parent)));
        assert!(project.set_output_bus(b, Some(parent)));
        project.track_mut(parent).unwrap().output_bus = Some(a);
        let before = project.clone();
        assert_eq!(
            project.add_submix("No", &[a, b]),
            Err(SubmixError::InvalidOutput)
        );
        assert_eq!(project, before);
    }

    #[test]
    fn track_and_group_limits_do_not_begin_the_edit() {
        let mut project = Project::default();
        let a = project.add_track("A").unwrap();
        let b = project.add_track("B").unwrap();
        while project.add_group_track("Group").is_some() {}
        let before = project.clone();
        assert_eq!(
            project.add_submix("No", &[a, b]),
            Err(SubmixError::GroupLimit)
        );
        assert_eq!(project, before);

        while project.add_track("Fill").is_some() {}
        let before = project.clone();
        assert_eq!(
            project.add_submix("No", &[a, b]),
            Err(SubmixError::TrackLimit)
        );
        assert_eq!(project, before);
    }
}
