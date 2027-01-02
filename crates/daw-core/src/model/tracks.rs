//! Adding, renaming, moving, duplicating and deleting tracks, returns and groups.

use super::*;

impl Project {
    /// `base` if no track uses it yet, otherwise the first free `base 2`,
    /// `base 3`, … A trailing number is counted on rather than repeated, so a
    /// taken "Track 1" gives "Track 2", not "Track 1 2". Track pickers (sends,
    /// outputs, sidechains, automation) list tracks by name, so new tracks
    /// never repeat one.
    #[must_use]
    pub fn unique_track_name(&self, base: &str) -> String {
        let taken = |name: &str| self.tracks.iter().any(|t| t.name == name);
        if !taken(base) {
            return base.to_owned();
        }
        let (stem, start) = match base.rsplit_once(' ') {
            Some((stem, digits))
                if !stem.is_empty()
                    && !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (
                    stem,
                    digits.parse::<u64>().map_or(2, |n| n.saturating_add(1)),
                )
            }
            _ => (base, 2),
        };
        (start..)
            .take(MAX_TRACKS + 1)
            .map(|n| format!("{stem} {n}"))
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_owned())
    }

    /// Appends a new instrument track and returns its unique ID. The name is
    /// numbered if another track already uses it (see [`Self::unique_track_name`]).
    pub fn add_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.tracks.len() >= MAX_TRACKS {
            return None;
        }
        let id = self.allocate_id();
        let color = self.next_track_color();
        let name = self.unique_track_name(&name.into());
        self.tracks.push(Shared::new(Track {
            id,
            name,
            volume: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            monitor_input: true,
            patch: SynthPatch::default(),
            filter: FilterParams::default(),
            clips: Vec::new(),
            take_versions: Default::default(),
            audio_clips: Vec::new(),
            frozen: None,
            clap_instrument: None,
            clap_effects: Vec::new(),
            legacy_clap_effect: None,
            kind: TrackKind::Instrument,
            output_bus: None,
            hardware_output: None,
            automation_mode: None,
            vca: None,
            edit_group: 0,
            folder: String::new(),
            lane_height: None,
            sends: Vec::new(),
            send_automation: Vec::new(),
            color: Some(color),
            volume_automation: AutomationLane::default(),
            pan_automation: AutomationLane::default(),
            param_automation: Vec::new(),
            input_trim_db: 0.0,
            phase_invert: false,
            stereo_width: 1.0,
            modulators: Vec::new(),
            note_fx: Vec::new(),
            midi_input_port: None,
            midi_input_channel: None,
            midi_output_port: None,
            midi_output_channel: 0,
            input_source: TrackInputSource::Midi,
        }));
        Some(id)
    }

    /// Number of return tracks.
    #[must_use]
    pub fn return_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_return()).count()
    }

    /// Appends a return track (a send-effect bus). `None` at the track or return limit.
    pub fn add_return_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.return_count() >= MAX_RETURNS {
            return None;
        }
        let id = self.add_track(name)?;
        let track = self.track_mut(id)?;
        track.kind = TrackKind::Return;
        track.monitor_input = false;
        track.volume = 1.0;
        Some(id)
    }

    /// Number of group (submix) tracks.
    #[must_use]
    pub fn group_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_group()).count()
    }

    /// Appends a group bus track. `None` at the track or group limit.
    pub fn add_group_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.group_count() >= MAX_GROUPS {
            return None;
        }
        let id = self.add_track(name)?;
        let track = self.track_mut(id)?;
        track.kind = TrackKind::Group;
        track.monitor_input = false;
        track.volume = 1.0;
        Some(id)
    }

    /// Number of VCA faders.
    #[must_use]
    pub fn vca_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_vca()).count()
    }

    /// Appends a VCA fader track. `None` at the track or VCA limit.
    pub fn add_vca_track(&mut self, name: impl Into<String>) -> Option<u64> {
        if self.vca_count() >= MAX_VCAS {
            return None;
        }
        let id = self.add_track(name)?;
        let track = self.track_mut(id)?;
        track.kind = TrackKind::Vca;
        track.monitor_input = false;
        track.volume = 1.0;
        Some(id)
    }

    /// Assigns `track_id` to the VCA `vca` (`None` clears it). Refuses a
    /// target that is not a VCA and never links a VCA to another VCA.
    /// Returns whether the assignment changed.
    pub fn set_track_vca(&mut self, track_id: u64, vca: Option<u64>) -> bool {
        if let Some(vca) = vca
            && !self.track(vca).is_some_and(Track::is_vca)
        {
            return false;
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        let vca = vca.filter(|_| !track.is_vca());
        if track.vca == vca {
            return false;
        }
        track.vca = vca;
        true
    }

    /// The tracks assigned to VCA `vca_id`, in track order.
    #[must_use]
    pub fn vca_members(&self, vca_id: u64) -> Vec<u64> {
        self.tracks
            .iter()
            .filter(|t| t.vca == Some(vca_id))
            .map(|t| t.id)
            .collect()
    }

    /// Linear gain the VCA `vca_id` applies to its members at `tick`: its
    /// volume lane when active, otherwise its fader, and silence while the
    /// VCA is muted. `1.0` when `vca_id` is not a VCA.
    #[must_use]
    pub fn vca_gain_at(&self, vca_id: u64, tick: u64) -> f32 {
        let Some(vca) = self.track(vca_id).filter(|t| t.is_vca()) else {
            return 1.0;
        };
        if vca.muted {
            return 0.0;
        }
        let lane = &vca.volume_automation;
        let gain = if lane.is_active() {
            lane.value_at(tick).unwrap_or(vca.volume)
        } else {
            vca.volume
        };
        if gain.is_finite() {
            gain.clamp(0.0, 1.5)
        } else {
            1.0
        }
    }

    /// Use the oldest format that preserves all saved data. Older readers
    /// silently lose an enabled journal's link to its decisions on re-save.
    #[must_use]
    pub fn required_format_version(&self) -> u32 {
        let has_fade_offsets = self.tracks.iter().any(|t| {
            t.audio_clips.iter().chain(t.frozen.iter()).any(|c| {
                c.fade_in_offset_ticks > 0
                    || c.fade_out_offset_ticks > 0
                    || c.fade_in_sliced
                    || c.fade_out_sliced
            })
        });
        if has_fade_offsets {
            return 8;
        }
        if self.journal_id.is_some() {
            return 7;
        }
        let new_mode = |mode: Option<AutomationMode>| {
            matches!(mode, Some(AutomationMode::Write | AutomationMode::Trim))
        };
        let needs_six = new_mode(self.master_automation_mode)
            || self
                .tracks
                .iter()
                .any(|t| t.is_vca() || t.vca.is_some() || new_mode(t.automation_mode));
        if needs_six { 6 } else { 5 }
    }

    /// The least-used palette slot (lowest first), so new tracks step through the palette
    /// and fill gaps left by deleted tracks.
    pub fn next_track_color(&self) -> u8 {
        let mut used = [0_usize; TRACK_COLOR_COUNT as usize];
        for track in &self.tracks {
            if let Some(color) = track.color.filter(|&c| c < TRACK_COLOR_COUNT) {
                used[usize::from(color)] += 1;
            }
        }
        (0..TRACK_COLOR_COUNT)
            .min_by_key(|&c| used[usize::from(c)])
            .unwrap_or(0)
    }

    /// Renames `track_id` to a non-empty trimmed name. Returns `true` if changed.
    pub fn rename_track(&mut self, track_id: u64, name: impl Into<String>) -> bool {
        let candidate = name.into();
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(track) = self.track_mut(track_id) else {
            return false;
        };
        if track.name == trimmed {
            return false;
        }
        track.name = trimmed.to_owned();
        true
    }

    /// Moves `track_id` to position `index` (clamped to the last slot). Returns `true` if
    /// the order changed.
    pub fn move_track(&mut self, track_id: u64, index: usize) -> bool {
        let Some(from) = self.tracks.iter().position(|t| t.id == track_id) else {
            return false;
        };
        let to = index.min(self.tracks.len() - 1);
        if from == to {
            return false;
        }
        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);
        true
    }

    /// Copies `track_id` (settings, plug-ins, clips, and notes, all with fresh ids) into a
    /// new, unarmed track right after it. `None` at the track limit or for an unknown id.
    pub fn duplicate_track(&mut self, track_id: u64) -> Option<u64> {
        if self.tracks.len() >= MAX_TRACKS {
            return None;
        }
        let pos = self.tracks.iter().position(|t| t.id == track_id)?;
        if self.tracks[pos].is_return() && self.return_count() >= MAX_RETURNS {
            return None;
        }
        if self.tracks[pos].is_group() && self.group_count() >= MAX_GROUPS {
            return None;
        }
        if self.tracks[pos].is_vca() && self.vca_count() >= MAX_VCAS {
            return None;
        }
        // Budget preflight before cloning and re-identifying every note.
        if !self.note_events_fit(Self::track_note_events(&self.tracks[pos])) {
            return None;
        }
        let mut copy = Track::clone(&self.tracks[pos]);
        copy.id = self.allocate_id();
        copy.name = self.unique_track_name(&format!("{} copy", copy.name));
        copy.armed = false;
        let mut clip_copies = Vec::with_capacity(copy.clips.len());
        let has_versions = !copy.take_versions.saved.is_empty();
        for clip in &mut copy.clips {
            if has_versions && clip.takes.is_empty() {
                // Its versions know it by the ID it has now.
                clip.sources = vec![clip.source(0)];
            }
            let original = std::mem::replace(&mut clip.id, self.allocate_id());
            clip_copies.push((original, clip.id));
            clip.reassign_note_ids(|| self.allocate_id());
        }
        let mut new_ids = std::collections::HashMap::new();
        for clip in copy.audio_clips.iter_mut().chain(&mut copy.frozen) {
            let id = self.allocate_id();
            new_ids.insert(clip.id, id);
            clip.id = id;
        }
        for clip in copy.version_clips_mut() {
            clip.id = *new_ids.entry(clip.id).or_insert_with(|| self.allocate_id());
        }
        new_ids.extend(clip_copies.iter().copied());
        // The links of the copy are its own, like its clips.
        let mut links = self.mirror_phrase_links(&clip_copies);
        if has_versions {
            for version in &mut copy.take_versions.saved {
                for clip in &mut version.midi {
                    clip.id = *new_ids.entry(clip.id).or_insert_with(|| self.allocate_id());
                }
                for link in &mut version.phrases {
                    link.id = *links.entry(link.id).or_insert_with(|| self.allocate_id());
                    for clip in &mut link.clips {
                        *clip = *new_ids.entry(*clip).or_insert_with(|| self.allocate_id());
                    }
                }
            }
        }
        let id = copy.id;
        self.tracks.insert(pos + 1, copy.into());
        Some(id)
    }

    /// Remaps learned macro targets on `track_id` when modulator order
    /// changes: `map(old_index)` gives the new index, or `None` when that
    /// modulator was removed (the mapping is dropped).
    pub fn remap_midi_mod_indices(&mut self, track_id: u64, map: impl Fn(u8) -> Option<u8>) {
        self.midi_mappings
            .retain_mut(|mapping| match &mut mapping.target {
                MidiLearnTarget::TrackMacro {
                    track_id: owner,
                    mod_index,
                } if *owner == track_id => match map(*mod_index) {
                    Some(new_index) => {
                        *mod_index = new_index;
                        true
                    }
                    None => false,
                },
                _ => true,
            });
    }

    /// Whether deleting this track preserves the project's required tracks.
    pub fn can_delete_track(&self, track_id: u64) -> bool {
        let Some(track) = self.track(track_id) else {
            return false;
        };
        // Never leave the project trackless — including when the sole track
        // is a Return (an all-Return project can load, so the kind-based
        // guards below must not be the only protection).
        if self.tracks.len() <= 1 {
            return false;
        }
        if !track.is_return() && self.tracks.iter().filter(|t| !t.is_return()).count() <= 1 {
            return false;
        }
        if track.kind == TrackKind::Instrument
            && self
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Instrument)
                .count()
                <= 1
        {
            return false;
        }
        true
    }

    /// Deletes `track_id`, refusing to delete the last non-return track (a
    /// project must keep at least one instrument track). Returns `true` if removed.
    pub fn delete_track(&mut self, track_id: u64) -> bool {
        if !self.can_delete_track(track_id) {
            return false;
        }
        let Some(pos) = self.tracks.iter().position(|t| t.id == track_id) else {
            return false;
        };
        self.tracks.remove(pos);
        // Drop learn mappings that target the deleted track, and send
        // mappings that point at it as their return.
        self.midi_mappings.retain(|mapping| {
            midi_target_track_id(&mapping.target) != Some(track_id)
                && !matches!(
                    &mapping.target,
                    MidiLearnTarget::TrackSend { return_id, .. } if *return_id == track_id
                )
        });
        for track in &mut self.tracks {
            if track.sends.iter().any(|send| send.return_id == track_id) {
                track.sends.retain(|send| send.return_id != track_id);
            }
            track
                .send_automation
                .retain(|lane| lane.return_id != track_id);
            if track.output_bus == Some(track_id) {
                track.output_bus = None;
            }
            if track.vca == Some(track_id) {
                track.vca = None;
            }
            let clear_ref = |cfg: &mut ClapPluginConfig| {
                if cfg.sidechain_track_id == Some(track_id) {
                    cfg.sidechain_track_id = None;
                }
            };
            if let Some(cfg) = &mut track.clap_instrument {
                clear_ref(cfg);
            }
            for cfg in &mut track.clap_effects {
                clear_ref(cfg);
            }
            // Env followers of the deleted track keep the dangling id:
            // the engine reads a missing source as silence (0.0), never
            // as self-follow (which is reserved for an explicit `None`).
        }
        for cfg in &mut self.master_effects {
            if cfg.sidechain_track_id == Some(track_id) {
                cfg.sidechain_track_id = None;
            }
        }
        true
    }
}
