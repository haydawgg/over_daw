//! JSON and file load/save, format migrations and MIDI file import.

use super::*;

// Independent of playback budgets: leave room for recorded takes,
// hidden clip material and embedded plug-in state in repairable projects.
const MAX_PROJECT_BYTES: u64 = 256 * 1024 * 1024;

impl Project {
    /// Serializes this project to pretty-printed JSON. A sanitized clone
    /// is serialized so non-finite floats can never be written as `null`
    /// (which the loader would reject, bricking the project).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        let mut sanitized = self.clone();
        sanitized.sanitize_floats_for_save();
        sanitized.format_version = sanitized.required_format_version();
        serde_json::to_string_pretty(&sanitized)
    }

    /// Converts song-absolute warp marker ticks (format < 2) to
    /// clip-relative offsets. Markers before their clip's start (invalid in
    /// the old format too) are dropped.
    pub(super) fn migrate_warp_markers_to_clip_relative(&mut self) {
        for track in &mut self.tracks {
            if track
                .audio_clips
                .iter()
                .chain(&track.frozen)
                .all(|c| c.warp_markers.is_empty())
            {
                continue;
            }
            let track = &mut **track;
            for clip in track.audio_clips.iter_mut().chain(track.frozen.iter_mut()) {
                let start = clip.start_tick;
                clip.warp_markers.retain_mut(|marker| {
                    match marker.offset_ticks.checked_sub(start) {
                        Some(offset) => {
                            marker.offset_ticks = offset;
                            true
                        }
                        None => false,
                    }
                });
            }
        }
    }

    /// Parses a project from JSON and sanitizes all fields, IDs, and playback state.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        Ok(Self::from_json_with_report(json)?.0)
    }

    /// Like [`Self::from_json`], but also returns the repair notes
    /// collected while sanitizing (empty for a clean load; a silent
    /// legacy `format_version` 0 upgrade is not a repair). Files with a
    /// `format_version` newer than [`CURRENT_FORMAT_VERSION`] are
    /// rejected so they cannot be silently downgraded on re-save.
    pub fn from_json_with_report(json: &str) -> Result<(Self, Vec<String>), serde_json::Error> {
        // Check the version before parsing the whole project: a file from a
        // newer OverDAW may have a schema this build cannot read, and the
        // user should see why instead of a raw field-level serde error.
        #[derive(serde::Deserialize)]
        struct VersionProbe {
            #[serde(default)]
            format_version: u32,
        }
        if let Ok(probe) = serde_json::from_str::<VersionProbe>(json)
            && probe.format_version > CURRENT_FORMAT_VERSION
        {
            return Err(<serde_json::Error as serde::de::Error>::custom(format!(
                "project file requires a newer version of OverDAW \
                 (format_version {}, current {CURRENT_FORMAT_VERSION})",
                probe.format_version
            )));
        }
        let parsed: Self = serde_json::from_str(json)?;
        let (sanitized, notes) = parsed.sanitized_with_report();
        // Playback budgets are deliberately NOT enforced here: an
        // over-budget project must load so it can be repaired (safe-mode
        // editing). The UI refuses to prepare playback for it instead
        // (see `validate_loop_budgets` callers in daw-ui).
        Ok((sanitized, notes))
    }

    /// Writes pretty-printed JSON to `path`.
    pub fn save_to_file(&self, path: &Path) -> std::io::Result<()> {
        self.save_to_file_with_overwrite(path, true)
    }

    /// Publishes a complete project file, optionally requiring a new destination.
    pub fn save_to_file_with_overwrite(&self, path: &Path, overwrite: bool) -> std::io::Result<()> {
        // Playback budgets are not a serialization gate: an over-budget
        // project (e.g. one kept after recording) must remain saveable so
        // the work is never forced into deletion. Playback preparation is
        // where the budgets are enforced.
        let json = self
            .to_json_pretty()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        // Never publish a file this build would refuse to reopen.
        if json.len() as u64 > MAX_PROJECT_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "project exceeds the 256 MiB file limit; existing file left unchanged",
            ));
        }
        crate::file_io::write_atomically(path, json.as_bytes(), overwrite)
    }

    /// Reads and sanitizes a saved project file from `path`.
    pub fn load_from_file(path: &Path) -> std::io::Result<Self> {
        Ok(Self::load_from_file_with_report(path)?.0)
    }

    /// Like [`Self::load_from_file`], but also returns repair notes.
    pub fn load_from_file_with_report(path: &Path) -> std::io::Result<(Self, Vec<String>)> {
        let bytes = crate::file_io::read_limited(path, MAX_PROJECT_BYTES, "project")?;
        let json = String::from_utf8(bytes)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        Self::from_json_with_report(&json)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Imports parsed Standard MIDI tracks into the project up to `MAX_TRACKS`.
    ///
    /// Returns the IDs of the newly created tracks.
    pub fn import_midi(&mut self, imported: ImportedMidi) -> Vec<u64> {
        // Budget preflight: an import that could not be saved changes
        // nothing (no tempo/meter adoption, no partial tracks).
        let imported_notes: u128 = imported
            .tracks
            .iter()
            .map(|track| track.notes.len() as u128)
            .fold(0, u128::saturating_add);
        let imported_controls = imported
            .tracks
            .iter()
            .map(|track| track.control_events.len() as u128)
            .sum();
        if self
            .validate_with_midi_events(imported_notes.saturating_mul(2), imported_controls)
            .is_err()
        {
            return Vec::new();
        }
        // Notes are not the only timed content. Adopting a new conductor
        // would retime audio and MIDI controller-only performances alike.
        let has_musical_content = self.tracks.iter().any(|t| {
            t.frozen.is_some()
                || !t.audio_clips.is_empty()
                || t.clips
                    .iter()
                    .any(|c| !c.notes.is_empty() || !c.control_events.is_empty())
        });
        if !has_musical_content
            && self.signature_points.is_empty()
            && let Some(signature) = imported.time_signature
        {
            self.transport.time_signature = signature;
            self.signature_points = imported.signature_points;
        }
        if !has_musical_content
            && self.tempo_points.is_empty()
            && let Some(bpm) = imported.bpm
        {
            let before = self.tempo_map();
            self.transport.bpm = clamp_bpm(bpm);
            self.tempo_points = imported.tempo_points;
            self.retime_audio_for_tempo(&before);
        }

        let meter = self.signature_map();
        let mut created_tracks = Vec::new();

        for imp_track in imported.tracks {
            if self.tracks.len() >= MAX_TRACKS {
                break;
            }
            // An EndOfTrack past the last note is a rest the file means to
            // keep: the destination's bar lines don't change that phrase's
            // period. Many writers simply end the track at its last event,
            // which says nothing about the phrase, so fill that bar instead.
            // Otherwise the clip's next repetition starts early.
            let clip_len = if imp_track.has_trailing_rest() {
                imp_track.length_ticks
            } else {
                meter.bar_tick(meter.bar_index(imp_track.length_ticks.saturating_sub(1)) + 1)
            };
            let Some(tid) = self.add_track(imp_track.name) else {
                break;
            };
            // Preserve the track channel for new notes and hardware routing,
            // including GM percussion (channel 10). Leave mixed clips alone.
            let mut channels = imp_track
                .notes
                .iter()
                .map(|note| note.channel)
                .chain(imp_track.control_events.iter().map(|point| point.channel));
            if let Some(Some(channel)) = channels.next()
                && channels.all(|ch| ch == Some(channel))
                && let Some(track) = self.track_mut(tid)
            {
                track.midi_output_channel = channel.min(15);
            }
            if let Some(cid) = self.add_clip(tid, "MIDI Import", 0, clip_len) {
                for note in imp_track.notes {
                    let _ = self.add_note_with_channel(
                        tid,
                        cid,
                        note.pitch,
                        note.velocity,
                        note.start_tick,
                        note.duration_ticks,
                        note.channel,
                    );
                }
                // Bulk-insert control points: `add_control_point` per
                // point re-sorts the whole lane every time (O(N^2 log N)
                // on CC-dense files). Collect persistable points, sort
                // once, and dedup state values without collapsing ordered
                // RPN/NRPN commands or Data Increments/Decrements.
                let mut pending: Vec<MidiControlPoint> = Vec::new();
                for point in imp_track.control_events {
                    if !point.kind.is_persistable() {
                        continue;
                    }
                    pending.push(MidiControlPoint {
                        id: self.allocate_id(),
                        tick: point.tick,
                        kind: point.kind,
                        value: point.kind.clamp_value(point.value),
                        channel: point.channel,
                    });
                }
                crate::midi::prepare_imported_controls(&mut pending);
                if let Some(clip) = self.clip_mut(tid, cid) {
                    clip.control_events.extend(pending);
                    clip.control_events
                        .sort_by_key(|p| (p.tick, p.kind.dispatch_order()));
                }
            }
            created_tracks.push(tid);
        }

        created_tracks
    }
}
