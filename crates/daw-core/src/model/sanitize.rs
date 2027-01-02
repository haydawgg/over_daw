//! Load-time repair (`Project::sanitized`) and save-time float sanitizing.

use super::*;

pub(super) fn finite32(value: &mut f32, fallback: f32) -> bool {
    if !value.is_finite() {
        *value = fallback;
        true
    } else {
        false
    }
}

impl Project {
    /// Sanitizes deserialized or imported project values into safe finite ranges, guarantees
    /// at least one track exists, and repairs any zero (`id == 0`) or duplicate entity IDs.
    #[must_use]
    pub fn sanitized(self) -> Self {
        self.sanitized_with_report().0
    }

    /// Like [`Self::sanitized`], but also returns concise repair notes for
    /// every category of loaded data sanitization actually changed
    /// (non-finite floats, truncated tracks, duplicate/zero IDs, invalid
    /// output buses, stripped orphan lanes/targets, missing send targets).
    /// A legacy `format_version` of 0 upgrades silently with no note.
    ///
    /// The steps run in a fixed order: later steps validate references
    /// against what earlier ones kept, and ID repair hands out fresh IDs in
    /// traversal order, so reordering them changes the repaired project.
    pub fn sanitized_with_report(mut self) -> (Self, Vec<String>) {
        let loaded_format = self.format_version;
        let mut notes: Vec<String> = Vec::new();
        let mut counts = RepairCounts::default();
        self.repair_format(&mut notes);
        self.repair_track_list(&mut notes);
        self.assign_missing_track_colors();
        let tempo = self.repair_transport(&mut notes);
        self.repair_master_rack();
        let mut ids = self.id_repairer();
        for track in &mut self.tracks {
            repair_track(track, &mut ids, &mut counts, loaded_format, &tempo);
        }
        self.cap_bus_tracks();
        self.repair_vcas();
        counts.invalid_hardware_outputs = self.repair_hardware_outputs();
        counts.invalid_output_buses = self.repair_output_buses();
        self.repair_sidechains();
        let return_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_return())
            .map(|t| t.id)
            .collect();
        // MIDI Learn mappings are sanitized last, once track IDs, plug-ins,
        // modulators, and returns are final: validating earlier would check
        // shapes that later shrink (or IDs that later get reassigned).
        self.repair_midi_mappings(&return_ids);
        counts.missing_send_targets = self.repair_sends(&return_ids);
        self.repair_markers(&mut ids);
        counts.id_repairs = ids.repairs;
        counts.push_notes(&mut notes);
        self.ensure_valid_next_id();
        // Older files have no plug-in uids: assign them and bind every lane,
        // modulator target and MIDI mapping to the plug-in at its slot.
        self.normalize_derived_state();
        notes.extend(self.adopt_named_comps());
        // Format 3: legacy master Delay/Reverb switches become rack plug-ins.
        // Inserted after references are bound (so existing inserts keep
        // their automation), then normalized for uids and slots.
        if let Some(note) = self.migrate_master_builtin_fx() {
            notes.push(note);
            self.normalize_plugin_refs();
        }
        self.validate_song_lab();
        match self.repair_phrase_links() {
            0 => {}
            1 => notes.push("1 clip no longer matched its linked copies and is independent".into()),
            n => notes.push(format!(
                "{n} clips no longer matched their linked copies and are independent"
            )),
        }
        (self, notes)
    }

    /// Replaces non-finite floats, runs the format-2 warp migration, and
    /// stamps the current format version.
    fn repair_format(&mut self, notes: &mut Vec<String>) {
        let repaired_floats = self.sanitize_floats_for_save();
        if repaired_floats > 0 {
            notes.push(format!(
                "replaced {repaired_floats} non-finite float value(s)"
            ));
        }
        if self.format_version < 2 {
            // Format 2: warp markers became clip-relative.
            self.migrate_warp_markers_to_clip_relative();
        }
        self.format_version = CURRENT_FORMAT_VERSION;
    }

    /// Caps the track count and guarantees an instrument track exists.
    fn repair_track_list(&mut self, notes: &mut Vec<String>) {
        if self.tracks.len() > MAX_TRACKS {
            notes.push(format!(
                "truncated {} extra track(s) past the {}-track limit",
                self.tracks.len() - MAX_TRACKS,
                MAX_TRACKS
            ));
        }
        self.tracks.truncate(MAX_TRACKS);
        // A project must always contain an instrument track (buses have no
        // clips, so a Group/Return-only project cannot hold any content).
        // Returns and groups past their caps are demoted to instruments
        // further down, so those count as instruments here.
        let will_have_instrument = self
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Instrument)
            || self.tracks.iter().filter(|t| t.is_return()).count() > MAX_RETURNS
            || self.tracks.iter().filter(|t| t.is_group()).count() > MAX_GROUPS
            || self.tracks.iter().filter(|t| t.is_vca()).count() > MAX_VCAS;
        if !will_have_instrument {
            // Unreachable at MAX_TRACKS (capped buses would be demoted), but
            // never push past the limit.
            self.tracks.truncate(MAX_TRACKS - 1);
            let fresh_id = self
                .tracks
                .iter()
                .map(|track| track.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            self.tracks
                .push(Shared::new(fallback_instrument_track(fresh_id)));
            notes.push(
                "replaced empty or bus-only track list with a fresh instrument track".to_owned(),
            );
        }
    }

    /// Older projects have no stored colors: hand out palette slots in track order.
    fn assign_missing_track_colors(&mut self) {
        for i in 0..self.tracks.len() {
            if self.tracks[i]
                .color
                .is_none_or(|color| color >= TRACK_COLOR_COUNT)
            {
                self.tracks[i].color = None;
                self.tracks[i].color = Some(self.next_track_color());
            }
        }
    }

    /// Repairs tempo, meter, loop and punch state. Returns the tempo map
    /// (built from the repaired tempo points) that clip repair measures
    /// audio windows against.
    fn repair_transport(&mut self, notes: &mut Vec<String>) -> TempoMap {
        self.transport.playing = false;
        self.transport.bpm = clamp_bpm(self.transport.bpm);
        normalize_tempo_points(&mut self.tempo_points);
        crate::normalize_signature_points(&mut self.signature_points);
        let tempo = self.tempo_map();
        self.transport.time_signature.numerator = self.transport.time_signature.numerator.max(1);
        // Meter denominators are note values: only powers of two up to 32
        // are meaningful (MIDI export stores the exponent, the grid divides
        // a whole note by it). Anything else falls back to quarter notes.
        if !matches!(
            self.transport.time_signature.denominator,
            1 | 2 | 4 | 8 | 16 | 32
        ) {
            notes.push(format!(
                "replaced unsupported time-signature denominator {} with 4",
                self.transport.time_signature.denominator
            ));
            self.transport.time_signature.denominator = 4;
        }
        self.repair_loop_and_punch_regions();
        tempo
    }

    fn repair_loop_and_punch_regions(&mut self) {
        if self.transport.loop_region.end_tick <= self.transport.loop_region.start_tick {
            // Repair downward when the end would saturate at u64::MAX, so the
            // region stays valid instead of collapsing to zero length.
            let bar_ticks = self
                .signature_map()
                .at(self.transport.loop_region.start_tick)
                .ticks_per_bar();
            if self
                .transport
                .loop_region
                .start_tick
                .saturating_add(bar_ticks)
                > self.transport.loop_region.start_tick
            {
                self.transport.loop_region.end_tick = self
                    .transport
                    .loop_region
                    .start_tick
                    .saturating_add(bar_ticks);
            } else {
                self.transport.loop_region.start_tick = self
                    .transport
                    .loop_region
                    .end_tick
                    .saturating_sub(bar_ticks);
            }
        }
        if self.transport.punch_region.punch_out && !self.transport.punch_region.is_valid() {
            self.transport.punch_region.end_tick =
                self.transport.punch_region.start_tick.saturating_add(
                    self.signature_map()
                        .at(self.transport.punch_region.start_tick)
                        .ticks_per_bar(),
                );
        }
    }

    /// Repairs master volume, the legacy master FX, the master insert rack
    /// and its parameter lanes.
    fn repair_master_rack(&mut self) {
        self.master_volume = if self.master_volume.is_finite() {
            self.master_volume.clamp(0.0, 1.5)
        } else {
            default_master_volume()
        };
        self.master_delay = self.master_delay.sanitized();
        self.master_reverb = self.master_reverb.sanitized();
        self.master_volume_automation.sanitize(0.0..=1.5);
        // Bind automation lanes and MIDI mappings to stable plug-in uids
        // before invalid configs are stripped: slot indices shift afterwards,
        // so an unbound lane on a later valid insert would otherwise be
        // mistaken for an orphan and dropped. Normalize a second time after
        // the strip so surviving uids re-derive their new slots.
        self.normalize_plugin_refs();
        self.master_effects.retain(ClapPluginConfig::is_valid);
        self.master_effects.truncate(MAX_TRACK_EFFECTS);
        self.normalize_plugin_refs();
        let master_effect_uids: Vec<u64> = self.master_effects.iter().map(|c| c.uid).collect();
        let master_effect_count = self.master_effects.len();
        let mut seen_master_params = Vec::new();
        self.master_param_automation.retain(|p| {
            let key = (p.slot, p.param_id);
            let uid_exists = p.plugin_uid == 0 || master_effect_uids.contains(&p.plugin_uid);
            let slot_exists = if p.plugin_uid != 0 {
                true
            } else {
                usize::from(p.slot) >= 1 && usize::from(p.slot) <= master_effect_count
            };
            let keep = slot_exists
                && uid_exists
                && p.min.is_finite()
                && p.max.is_finite()
                && p.max >= p.min
                && !seen_master_params.contains(&key);
            // Only kept lanes claim their key: a discarded (invalid)
            // duplicate must not shadow a later valid lane.
            if keep {
                seen_master_params.push(key);
            }
            keep
        });
        self.master_param_automation.truncate(MAX_PARAM_LANES);
        for param in &mut self.master_param_automation {
            param.lane.sanitize(0.0..=1.0);
        }
    }

    /// Starts ID repair: fresh IDs are allocated above every ID already in
    /// the project, so a repair never collides with a later valid entity.
    fn id_repairer(&self) -> IdRepairer {
        let mut max_id = 0_u64;
        for track in &self.tracks {
            max_id = max_id.max(track.id);
            for clip in &track.clips {
                max_id = max_id.max(clip.id);
                for note in clip.notes.iter().chain(&clip.trimmed_notes) {
                    max_id = max_id.max(note.id);
                }
                for point in clip
                    .control_events
                    .iter()
                    .chain(&clip.trimmed_control_events)
                {
                    max_id = max_id.max(point.id);
                }
                for take in clip.takes.iter().chain(&clip.trimmed_takes) {
                    for note in &take.notes {
                        max_id = max_id.max(note.id);
                    }
                    for point in &take.control_events {
                        max_id = max_id.max(point.id);
                    }
                }
                for source in &clip.sources {
                    max_id = max_id.max(source.id);
                }
            }
            for audio_clip in track.media_clips() {
                max_id = max_id.max(audio_clip.id);
            }
            max_id = max_id.max(track.max_version_id());
        }
        for marker in &self.markers {
            max_id = max_id.max(marker.id);
        }
        let next_fresh = max_id.saturating_add(1).max(1);
        IdRepairer {
            seen: HashSet::new(),
            // max_id can itself be the master-bus sentinel; never start
            // fresh IDs there.
            next_fresh: if next_fresh == MASTER_BUS_ID {
                1
            } else {
                next_fresh
            },
            repairs: 0,
        }
    }

    /// Keeps the first `MAX_VCAS` VCAs (extras become plain instruments) and
    /// clears member links that do not name a surviving VCA.
    fn repair_vcas(&mut self) {
        let mut vcas = 0;
        for track in &mut self.tracks {
            if track.is_vca() {
                vcas += 1;
                if vcas > MAX_VCAS {
                    track.kind = TrackKind::Instrument;
                }
            }
        }
        let vca_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_vca())
            .map(|t| t.id)
            .collect();
        for track in &mut self.tracks {
            if track
                .vca
                .is_some_and(|id| track.is_vca() || !vca_ids.contains(&id))
            {
                track.vca = None;
            }
        }
    }

    /// Keeps the first `MAX_RETURNS` returns and `MAX_GROUPS` groups;
    /// extras become plain instruments.
    fn cap_bus_tracks(&mut self) {
        let mut returns = 0;
        for track in &mut self.tracks {
            if track.is_return() {
                returns += 1;
                if returns > MAX_RETURNS {
                    track.kind = TrackKind::Instrument;
                }
            }
        }
        let mut groups = 0;
        for track in &mut self.tracks {
            if track.is_group() {
                groups += 1;
                if groups > MAX_GROUPS {
                    track.kind = TrackKind::Instrument;
                }
            }
        }
    }

    /// Clears out-of-range direct hardware outputs and conflicting bus
    /// assignments. A valid hardware output wins over a corrupt/conflicting
    /// bus assignment so hand-edited routing cannot silently keep a bus copy.
    fn repair_hardware_outputs(&mut self) -> usize {
        let mut cleared = 0;
        for track in &mut self.tracks {
            let track = &mut **track;
            if let Some(pair) = track.hardware_output
                && (usize::from(pair) >= MAX_OUTPUT_PAIRS || track.output_bus.is_some())
            {
                if usize::from(pair) >= MAX_OUTPUT_PAIRS {
                    track.hardware_output = None;
                } else {
                    track.output_bus = None;
                }
                cleared += 1;
            }
        }
        cleared
    }

    /// Output buses point at a surviving group or return. Nesting is
    /// allowed; self-links and cycles are cleared (a loaded file must not
    /// feed audio back into itself). Returns how many were cleared.
    fn repair_output_buses(&mut self) -> usize {
        let bus_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_group() || t.is_return())
            .map(|t| t.id)
            .collect();
        let group_ids: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| t.is_group())
            .map(|t| t.id)
            .collect();
        let mut edges = self.routing_edges();
        let mut cleared = 0;
        for track in &mut self.tracks {
            let track = &mut **track;
            let instrument = !track.is_group() && !track.is_return();
            let invalid = track.output_bus.is_some_and(|id| {
                id == track.id
                    || !bus_ids.contains(&id)
                    || routing_reaches(&edges, id, track.id)
                    // Instruments feed groups; returns are fed by sends.
                    || (instrument && !group_ids.contains(&id))
            });
            if invalid {
                cleared += 1;
                track.output_bus = None;
                // Keep the edge snapshot current so clearing one node of a
                // hand-edited A <-> B cycle does not also clear the other.
                if let Some(edge) = edges.iter_mut().find(|edge| edge.0 == track.id) {
                    edge.1 = None;
                }
            }
        }
        cleared
    }

    /// Every track's audio edges: its output bus and the returns its
    /// audible sends (or enabled send lanes) feed.
    fn routing_edges(&self) -> Vec<RoutingEdge> {
        self.tracks
            .iter()
            .map(|t| {
                let lane_enabled = |return_id: u64| {
                    t.send_automation
                        .iter()
                        .any(|lane| lane.return_id == return_id && lane.lane.enabled)
                };
                let mut sends: Vec<u64> = t
                    .sends
                    .iter()
                    .filter(|send| send.level > 0.0 || lane_enabled(send.return_id))
                    .map(|send| send.return_id)
                    .collect();
                sends.extend(
                    t.send_automation
                        .iter()
                        .filter(|lane| {
                            lane.lane.enabled
                                && !t.sends.iter().any(|send| send.return_id == lane.return_id)
                        })
                        .map(|lane| lane.return_id),
                );
                (t.id, t.output_bus, sends)
            })
            .collect()
    }

    /// Sidechain sources must be other existing tracks.
    fn repair_sidechains(&mut self) {
        let all_ids: Vec<u64> = self.tracks.iter().map(|t| t.id).collect();
        for track in &mut self.tracks {
            let track = &mut **track;
            let own_id = track.id;
            let clear_invalid = |cfg: &mut ClapPluginConfig| {
                if cfg
                    .sidechain_track_id
                    .is_some_and(|id| id == own_id || !all_ids.contains(&id))
                {
                    cfg.sidechain_track_id = None;
                }
            };
            if let Some(cfg) = &mut track.clap_instrument {
                clear_invalid(cfg);
            }
            for cfg in &mut track.clap_effects {
                clear_invalid(cfg);
            }
            // Env followers of a deleted track keep their (now dangling)
            // source id: the engine reads a missing source as silence.
            // Clearing to `None` would silently switch the follower to
            // self-following.
        }
        for cfg in &mut self.master_effects {
            if cfg
                .sidechain_track_id
                .is_some_and(|id| !all_ids.contains(&id))
            {
                cfg.sidechain_track_id = None;
            }
        }
    }

    /// Clamps MIDI Learn sources and ranges, drops duplicate sources, and
    /// drops mappings whose target no longer exists.
    fn repair_midi_mappings(&mut self, return_ids: &[u64]) {
        for mapping in &mut self.midi_mappings {
            mapping.source.channel = mapping.source.channel.min(15);
            match &mut mapping.source.kind {
                MidiLearnSourceKind::Cc(cc) | MidiLearnSourceKind::Note(cc) => {
                    *cc = (*cc).min(127);
                }
            }
            if !mapping.min.is_finite() {
                mapping.min = 0.0;
            }
            if !mapping.max.is_finite() {
                mapping.max = 1.0;
            }
            mapping.min = mapping.min.clamp(0.0, 1.0);
            mapping.max = mapping.max.clamp(0.0, 1.0);
            if mapping.max < mapping.min {
                std::mem::swap(&mut mapping.min, &mut mapping.max);
            }
        }
        let mut seen_sources = Vec::new();
        self.midi_mappings.retain(|mapping| {
            let keep = !seen_sources.contains(&mapping.source);
            seen_sources.push(mapping.source);
            keep
        });
        let track_shapes: Vec<(u64, bool, usize, usize, Vec<u64>)> = self
            .tracks
            .iter()
            .map(|track| {
                (
                    track.id,
                    track.clap_instrument.is_some(),
                    track.clap_effects.len(),
                    track.modulators.len(),
                    std::iter::once(track.clap_instrument.as_ref().map(|cfg| cfg.uid))
                        .chain(track.clap_effects.iter().map(|cfg| Some(cfg.uid)))
                        .flatten()
                        .collect(),
                )
            })
            .collect();
        let master_effect_uids: Vec<u64> = self.master_effects.iter().map(|c| c.uid).collect();
        let master_effect_count = self.master_effects.len();
        self.midi_mappings.retain(|mapping| {
            // Master-rack parameters: slot n = master insert n - 1 (the
            // master bus is not a track, so it has no entry below).
            if let MidiLearnTarget::ClapParam {
                track_id: MASTER_BUS_ID,
                slot,
                plugin_uid,
                ..
            } = mapping.target
            {
                return if plugin_uid != 0 {
                    master_effect_uids.contains(&plugin_uid)
                } else {
                    (1..=master_effect_count).contains(&usize::from(slot))
                };
            }
            let Some(track_id) = midi_target_track_id(&mapping.target) else {
                return true;
            };
            let Some(&(_, has_instrument, effects, modulators, ref chain_uids)) =
                track_shapes.iter().find(|(id, ..)| *id == track_id)
            else {
                return false;
            };
            match &mapping.target {
                MidiLearnTarget::TrackSend { return_id, .. } => return_ids.contains(return_id),
                MidiLearnTarget::TrackMacro { mod_index, .. } => {
                    usize::from(*mod_index) < modulators
                }
                MidiLearnTarget::ClapParam {
                    slot, plugin_uid, ..
                } => {
                    if *plugin_uid != 0 {
                        chain_uids.contains(plugin_uid)
                    } else if *slot == 0 {
                        has_instrument
                    } else {
                        usize::from(*slot) <= effects
                    }
                }
                _ => true,
            }
        });
        // Truncate only after invalid targets are pruned, or a valid mapping
        // past the cap is discarded while the first 256 contain orphans.
        self.midi_mappings.truncate(MAX_MIDI_MAPPINGS);
    }

    /// Keeps only sends and send lanes that point at a surviving return
    /// (one each per return). Returns how many were stripped.
    fn repair_sends(&mut self, return_ids: &[u64]) -> usize {
        let mut stripped = 0;
        for track in &mut self.tracks {
            let sends_before = track.sends.len();
            let mut seen = Vec::new();
            track.sends.retain(|send| {
                let keep = return_ids.contains(&send.return_id) && !seen.contains(&send.return_id);
                seen.push(send.return_id);
                keep
            });
            stripped += sends_before - track.sends.len();
            for send in &mut track.sends {
                send.level = if send.level.is_finite() {
                    send.level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
            let auto_before = track.send_automation.len();
            let mut seen = Vec::new();
            track.send_automation.retain(|lane| {
                let keep = return_ids.contains(&lane.return_id) && !seen.contains(&lane.return_id);
                seen.push(lane.return_id);
                keep
            });
            track.send_automation.truncate(MAX_RETURNS);
            stripped += auto_before - track.send_automation.len();
            for auto in &mut track.send_automation {
                auto.lane.sanitize(0.0..=1.0);
            }
        }
        stripped
    }

    fn repair_markers(&mut self, ids: &mut IdRepairer) {
        for marker in &mut self.markers {
            ids.repair(&mut marker.id);
            if marker.name.trim().is_empty() {
                marker.name = "Marker".into();
            }
        }
        self.markers.sort_by_key(|m| m.tick);
    }

    /// Replaces every non-finite float in the project with a finite
    /// fallback. `serde_json` serializes NaN/infinity as `null`, which
    /// fails to deserialize back into `f32`/`f64` fields — one corrupt
    /// volume or param lane would brick the whole saved project (and any
    /// recovery snapshot). Idempotent; safe to call before serializing.
    /// Returns how many non-finite floats were replaced.
    pub fn sanitize_floats_for_save(&mut self) -> usize {
        fn finite64(value: &mut f64, fallback: f64) -> bool {
            if !value.is_finite() {
                *value = fallback;
                true
            } else {
                false
            }
        }
        fn sanitize_lane(lane: &mut AutomationLane) -> usize {
            let mut repaired = 0usize;
            for point in &mut lane.points {
                repaired += usize::from(finite32(&mut point.value, 0.0));
                repaired += usize::from(finite32(&mut point.curve, 0.0));
            }
            repaired
        }
        fn sanitize_audio_clip(clip: &mut AudioClip) -> usize {
            let mut repaired = usize::from(finite64(&mut clip.offset_secs, 0.0));
            // Do not invent a dropout at zero or erase any valid marker
            // when a recording's gap endpoint is unknown.
            clip.recording_gaps.retain(|&(start, end)| {
                repaired += usize::from(!start.is_finite()) + usize::from(!end.is_finite());
                start.is_finite() && end.is_finite()
            });
            repaired += usize::from(finite32(&mut clip.gain, 1.0));
            repaired += usize::from(finite32(&mut clip.detune_cents, 0.0));
            clip.pitch_semitones = clip.pitch_semitones.clamp(-24, 24);
            clip.detune_cents = clip.detune_cents.clamp(-100.0, 100.0);
            if clip
                .source_window_secs
                .is_some_and(|secs| !secs.is_finite())
            {
                clip.source_window_secs = None;
                repaired += 1;
            }
            if clip
                .unwarped_take_window
                .is_some_and(|(_, secs)| !secs.is_finite())
            {
                clip.unwarped_take_window = None;
                repaired += 1;
            }
            for marker in &mut clip.warp_markers {
                repaired += usize::from(finite64(&mut marker.source_secs, clip.offset_secs));
            }
            for take in &mut clip.takes {
                repaired += usize::from(finite64(&mut take.offset_secs, 0.0));
            }
            repaired
        }
        let mut repaired = 0usize;

        if !self.transport.bpm.is_finite() {
            self.transport.bpm = DEFAULT_BPM;
            repaired += 1;
        }
        for point in &mut self.tempo_points {
            repaired += finite64(&mut point.bpm, DEFAULT_BPM) as usize;
        }
        repaired += finite32(&mut self.master_volume, default_master_volume()) as usize;
        for snapshot in self.mixes.iter_mut().flatten() {
            repaired += snapshot.sanitize_floats_for_save();
        }
        repaired += sanitize_lane(&mut self.master_volume_automation);
        for param in &mut self.master_param_automation {
            repaired += finite64(&mut param.min, 0.0) as usize;
            if !param.max.is_finite() {
                param.max = param.min + 1.0;
                repaired += 1;
            }
            repaired += sanitize_lane(&mut param.lane);
        }
        repaired += [
            self.master_delay.time_ms,
            self.master_delay.feedback,
            self.master_delay.mix,
            self.master_reverb.size,
            self.master_reverb.damping,
            self.master_reverb.mix,
        ]
        .iter()
        .filter(|value| !value.is_finite())
        .count();
        self.master_delay = self.master_delay.sanitized();
        self.master_reverb = self.master_reverb.sanitized();
        for track in &mut self.tracks {
            repaired += finite32(&mut track.volume, 0.8) as usize;
            repaired += finite32(&mut track.pan, 0.0) as usize;
            repaired += finite32(&mut track.input_trim_db, 0.0) as usize;
            repaired += finite32(&mut track.stereo_width, 1.0) as usize;
            if track.lane_height.is_some_and(|h| !h.is_finite()) {
                track.lane_height = None;
                repaired += 1;
            }
            repaired += finite32(&mut track.patch.gain, 0.25) as usize;
            repaired += [
                track.patch.adsr.attack_secs,
                track.patch.adsr.decay_secs,
                track.patch.adsr.sustain_level,
                track.patch.adsr.release_secs,
                track.filter.cutoff_hz,
                track.filter.resonance,
                track.filter.high_pass_hz,
            ]
            .iter()
            .filter(|value| !value.is_finite())
            .count();
            track.patch.adsr = track.patch.adsr.sanitized();
            track.filter = track.filter.sanitized();
            for send in &mut track.sends {
                repaired += finite32(&mut send.level, 0.0) as usize;
            }
            repaired += sanitize_lane(&mut track.volume_automation);
            repaired += sanitize_lane(&mut track.pan_automation);
            for lane in &mut track.send_automation {
                repaired += sanitize_lane(&mut lane.lane);
            }
            for lane in &mut track.param_automation {
                repaired += finite64(&mut lane.min, 0.0) as usize;
                if !lane.max.is_finite() {
                    lane.max = lane.min + 1.0;
                    repaired += 1;
                }
                repaired += sanitize_lane(&mut lane.lane);
            }
            for modulator in &mut track.modulators {
                match &mut modulator.source {
                    ModSource::Lfo {
                        rate_hz,
                        sync_beats,
                        phase,
                        ..
                    } => {
                        repaired += finite32(rate_hz, 1.0) as usize;
                        repaired += finite32(phase, 0.0) as usize;
                        if sync_beats.is_some_and(|beats| !beats.is_finite()) {
                            *sync_beats = None;
                            repaired += 1;
                        }
                    }
                    ModSource::EnvFollower {
                        attack_ms,
                        release_ms,
                        ..
                    } => {
                        repaired += finite32(attack_ms, 10.0) as usize;
                        repaired += finite32(release_ms, 100.0) as usize;
                    }
                    ModSource::Macro { value } => repaired += finite32(value, 0.0) as usize,
                }
                for target in &mut modulator.targets {
                    repaired += finite32(&mut target.depth, 0.0) as usize;
                }
            }
            for cfg in &mut track.note_fx {
                match cfg {
                    NoteFxConfig::Arpeggiator { gate, .. } => {
                        repaired += finite32(gate, 0.5) as usize
                    }
                    NoteFxConfig::NoteChance { probability, .. } => {
                        repaired += finite32(probability, 1.0) as usize
                    }
                    NoteFxConfig::Chord { .. } | NoteFxConfig::ScaleEnforcer { .. } => {}
                }
            }
            for clip in &mut track.audio_clips {
                repaired += sanitize_audio_clip(clip);
            }
            for clip in track.version_clips_mut() {
                repaired += sanitize_audio_clip(clip);
            }
            if let Some(frozen) = &mut track.frozen {
                repaired += sanitize_audio_clip(frozen);
            }
        }
        for mapping in &mut self.midi_mappings {
            repaired += finite32(&mut mapping.min, 0.0) as usize;
            repaired += finite32(&mut mapping.max, 1.0) as usize;
        }
        repaired
    }
}

/// Repairs counted during load-time sanitizing, reported as one note each.
#[derive(Default)]
struct RepairCounts {
    id_repairs: usize,
    orphan_param_lanes: usize,
    truncated_mod_targets: usize,
    invalid_output_buses: usize,
    invalid_hardware_outputs: usize,
    missing_send_targets: usize,
    invalid_patterns: usize,
}

impl RepairCounts {
    fn push_notes(&self, notes: &mut Vec<String>) {
        let Self {
            id_repairs,
            orphan_param_lanes,
            truncated_mod_targets,
            invalid_output_buses,
            invalid_hardware_outputs,
            missing_send_targets,
            invalid_patterns,
        } = self;
        if *id_repairs > 0 {
            notes.push(format!(
                "reassigned {id_repairs} zero/duplicate entity ID(s)"
            ));
        }
        if *orphan_param_lanes > 0 {
            notes.push(format!(
                "stripped {orphan_param_lanes} orphan param automation lane(s)"
            ));
        }
        if *truncated_mod_targets > 0 {
            notes.push(format!(
                "truncated {truncated_mod_targets} excess modulator target(s)"
            ));
        }
        if *invalid_patterns > 0 {
            notes.push(format!(
                "removed {invalid_patterns} damaged step pattern(s); their notes are kept"
            ));
        }
        if *invalid_output_buses > 0 {
            notes.push(format!(
                "cleared {invalid_output_buses} invalid output bus assignment(s)"
            ));
        }
        if *invalid_hardware_outputs > 0 {
            notes.push(format!(
                "cleared {invalid_hardware_outputs} invalid or conflicting hardware output assignment(s)"
            ));
        }
        if *missing_send_targets > 0 {
            notes.push(format!(
                "stripped {missing_send_targets} send(s) to missing returns"
            ));
        }
    }
}

/// Replaces zero and duplicate entity IDs with fresh ones, in the order
/// entities are visited, and counts the repairs.
#[derive(Default)]
struct IdRepairer {
    seen: HashSet<u64>,
    next_fresh: u64,
    repairs: usize,
}

impl IdRepairer {
    fn repair(&mut self, id: &mut u64) {
        if repair_unique_id(id, &mut self.seen, &mut self.next_fresh) {
            self.repairs += 1;
        }
    }
}

/// A track's routing: `(track id, output bus, return ids its sends feed)`.
type RoutingEdge = (u64, Option<u64>, Vec<u64>);

/// Whether audio leaving `from` can reach `target` over `edges`.
fn routing_reaches(edges: &[RoutingEdge], from: u64, target: u64) -> bool {
    let mut stack = vec![from];
    let mut seen: Vec<u64> = Vec::new();
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        // Shared downstream nodes must not be re-explored: a valid
        // diamond graph would otherwise be mistaken for a cycle.
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if let Some((_, bus, sends)) = edges.iter().find(|(edge, _, _)| *edge == id) {
            if let Some(bus) = bus {
                stack.push(*bus);
            }
            stack.extend(sends);
        }
    }
    false
}

/// The instrument track added when a loaded project has none.
fn fallback_instrument_track(id: u64) -> Track {
    Track {
        id,
        name: "Track 1".to_owned(),
        volume: 0.8,
        pan: 0.0,
        muted: false,
        solo: false,
        armed: true,
        monitor_input: true,
        patch: SynthPatch::default(),
        filter: FilterParams::default(),
        clips: Vec::new(),
        audio_clips: Vec::new(),
        take_versions: Default::default(),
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
        color: Some(0),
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
    }
}

/// Repairs one track and everything it owns. Track-local only: routing
/// and references between tracks are repaired afterwards.
fn repair_track(
    track: &mut Track,
    ids: &mut IdRepairer,
    counts: &mut RepairCounts,
    loaded_format: u32,
    tempo: &TempoMap,
) {
    ids.repair(&mut track.id);
    repair_track_mix(track);
    counts.truncated_mod_targets += repair_modulators(&mut track.modulators);
    repair_note_fx(&mut track.note_fx);
    repair_midi_io(track);
    track.patch.adsr = track.patch.adsr.sanitized();
    track.patch.gain = if track.patch.gain.is_finite() {
        track.patch.gain.clamp(0.0, 1.0)
    } else {
        0.25
    };
    track.filter = track.filter.sanitized();
    for clip in &mut track.clips {
        repair_midi_clip(clip, ids);
        // The Pattern Desk indexes and does u8 arithmetic on these fields;
        // a damaged pattern is dropped and the clip plays its notes.
        if clip
            .pattern
            .as_ref()
            .is_some_and(|pattern| !pattern.valid())
        {
            clip.pattern = None;
            counts.invalid_patterns += 1;
        }
    }
    for audio_clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
        repair_audio_clip(audio_clip, ids, loaded_format, tempo);
    }
    if !track.take_versions.saved.is_empty() {
        // Saved clips share IDs with the clips they were copied from.
        for clip in track.version_clips_mut() {
            repair_audio_clip(clip, &mut IdRepairer::default(), loaded_format, tempo);
        }
        track.change_version_midi(|mut clips| {
            for clip in &mut clips {
                repair_midi_clip(clip, &mut IdRepairer::default());
                clip.pattern = None;
            }
            clips
        });
        track.take_versions.tidy();
    }
    counts.orphan_param_lanes += repair_track_plugins(track);
    apply_track_kind_rules(track);
}

fn repair_track_mix(track: &mut Track) {
    track.patch.mpe.members = track.patch.mpe.members.min(15);
    track.patch.mpe.bend_semitones = track.patch.mpe.bend_semitones.clamp(1, 96);
    if track.edit_group > 16 {
        track.edit_group = 0;
    }
    track.folder = track.folder.chars().take(MAX_FOLDER_CHARS).collect();
    track.volume = if track.volume.is_finite() {
        track.volume.clamp(0.0, 1.5)
    } else {
        0.8
    };
    track.volume_automation.sanitize(0.0..=1.5);
    track.pan_automation.sanitize(-1.0..=1.0);
    track.pan = if track.pan.is_finite() {
        track.pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    track.input_trim_db = if track.input_trim_db.is_finite() {
        track.input_trim_db.clamp(-24.0, 24.0)
    } else {
        0.0
    };
    track.stereo_width = if track.stereo_width.is_finite() {
        track.stereo_width.clamp(0.0, 2.0)
    } else {
        1.0
    };
    track.lane_height = track
        .lane_height
        .filter(|h| h.is_finite())
        .map(|h| h.clamp(MIN_LANE_HEIGHT, MAX_LANE_HEIGHT));
}

/// Clamps modulator sources and targets. Returns how many excess targets
/// were truncated.
fn repair_modulators(modulators: &mut Vec<TrackModulator>) -> usize {
    let mut truncated = 0;
    modulators.truncate(MAX_MODULATORS);
    for modulator in modulators {
        match &mut modulator.source {
            ModSource::Lfo {
                rate_hz,
                sync_beats,
                phase,
                ..
            } => {
                *rate_hz = if rate_hz.is_finite() {
                    rate_hz.clamp(0.01, 64.0)
                } else {
                    1.0
                };
                *sync_beats = sync_beats.filter(|b| b.is_finite() && *b > 0.0);
                *phase = if phase.is_finite() {
                    phase.rem_euclid(1.0)
                } else {
                    0.0
                };
            }
            ModSource::EnvFollower {
                attack_ms,
                release_ms,
                ..
            } => {
                *attack_ms = if attack_ms.is_finite() {
                    attack_ms.clamp(0.1, 1_000.0)
                } else {
                    10.0
                };
                *release_ms = if release_ms.is_finite() {
                    release_ms.clamp(1.0, 5_000.0)
                } else {
                    100.0
                };
            }
            ModSource::Macro { value } => {
                *value = if value.is_finite() {
                    value.clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
        }
        let targets_before = modulator.targets.len();
        modulator.targets.truncate(MAX_MOD_TARGETS);
        truncated += targets_before - modulator.targets.len();
        for target in &mut modulator.targets {
            target.depth = if target.depth.is_finite() {
                target.depth.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
    }
    truncated
}

fn repair_note_fx(note_fx: &mut Vec<NoteFxConfig>) {
    note_fx.truncate(MAX_NOTE_FX);
    for fx in note_fx {
        match fx {
            NoteFxConfig::Arpeggiator { octaves, gate, .. } => {
                *octaves = (*octaves).clamp(1, 4);
                *gate = if gate.is_finite() {
                    gate.clamp(0.05, 1.0)
                } else {
                    0.9
                };
            }
            NoteFxConfig::ScaleEnforcer { root, kind, .. } => {
                *root %= 12;
                *kind = (*kind).min(7);
            }
            NoteFxConfig::NoteChance { probability, .. } => {
                *probability = if probability.is_finite() {
                    probability.clamp(0.0, 1.0)
                } else {
                    1.0
                };
            }
            NoteFxConfig::Chord { intervals, .. } => {
                for interval in intervals {
                    *interval = (*interval).clamp(-24, 24);
                }
            }
        }
    }
}

/// Clamps MIDI/audio input channels and clears blank port names.
fn repair_midi_io(track: &mut Track) {
    track.midi_input_channel = track.midi_input_channel.map(|channel| channel.min(15));
    track.midi_output_channel = track.midi_output_channel.min(15);
    track.input_source = match track.input_source {
        TrackInputSource::Midi => TrackInputSource::Midi,
        TrackInputSource::AudioStereo(channel) => TrackInputSource::AudioStereo(channel.min(15)),
        TrackInputSource::AudioMono(channel) => TrackInputSource::AudioMono(channel.min(15)),
    };
    if track
        .midi_input_port
        .as_deref()
        .is_some_and(|port| port.trim().is_empty())
    {
        track.midi_input_port = None;
    }
    if track
        .midi_output_port
        .as_deref()
        .is_some_and(|port| port.trim().is_empty())
    {
        track.midi_output_port = None;
    }
}

fn clamp_note(note: &mut MidiNote) {
    note.pitch = note.pitch.min(127);
    note.velocity = note.velocity.clamp(1, 127);
    note.duration_ticks = note.duration_ticks.max(1);
    note.channel = note.channel.map(|channel| channel.min(15));
}

/// Drops non-persistable control points, repairs their IDs and values, and
/// sorts them into playback order.
fn repair_control_points(points: &mut Vec<MidiControlPoint>, ids: &mut IdRepairer) {
    points.retain(|point| point.kind.is_persistable());
    for point in points.iter_mut() {
        ids.repair(&mut point.id);
        point.value = point.kind.clamp_value(point.value);
        point.channel = point.channel.map(|channel| channel.min(15));
    }
    points.sort_by_key(|point| point.dispatch_key());
}

fn repair_notes(visible: &mut [MidiNote], hidden: &mut [MidiNote], ids: &mut IdRepairer) {
    // Trimmed-note halves share their visible note's ID: follow its repair.
    let mut repaired = std::collections::HashMap::new();
    for note in visible {
        let old = note.id;
        ids.repair(&mut note.id);
        repaired.insert(old, note.id);
        clamp_note(note);
    }
    for note in hidden {
        if let Some(id) = repaired.remove(&note.id) {
            note.id = id;
        } else {
            ids.repair(&mut note.id);
        }
        clamp_note(note);
    }
}

impl Clip {
    /// Apply the same channel, note, controller and take rules as a loaded
    /// project. The caller still assigns fresh IDs in the destination.
    pub fn sanitize_for_paste(&mut self) {
        repair_midi_clip(self, &mut IdRepairer::default());
    }
}

impl AudioClip {
    /// Validate source windows, gaps and takes before retiming a copied clip.
    pub fn sanitize_for_paste(&mut self, tempo: &TempoMap) {
        repair_audio_clip(
            self,
            &mut IdRepairer::default(),
            CURRENT_FORMAT_VERSION,
            tempo,
        );
    }
}

fn repair_midi_clip(clip: &mut Clip, ids: &mut IdRepairer) {
    ids.repair(&mut clip.id);
    clip.length_ticks = clip.length_ticks.max(1);
    if clip.color.is_some_and(|c| c >= TRACK_COLOR_COUNT) {
        clip.color = None;
    }
    clip.loop_length_ticks = clip.loop_length_ticks.filter(|&cycle| cycle > 0);
    repair_notes(&mut clip.notes, &mut clip.trimmed_notes, ids);
    repair_control_points(&mut clip.trimmed_control_events, ids);
    repair_control_points(&mut clip.control_events, ids);
    // The active take is a mirror of the clip's own notes and
    // controls and shares their IDs by design; it is
    // overwritten from the clip below, so it must not go
    // through duplicate-ID repair (that would report every
    // valid take clip as corrupt and dirty it on each open).
    clip.active_take = clip.active_take.min(clip.takes.len().saturating_sub(1));
    let active = clip.active_take;
    clip.trimmed_takes.truncate(clip.takes.len());
    clip.sources.truncate(clip.takes.len().max(1));
    if let Some(prefix) = clip.trimmed_takes.get_mut(active) {
        *prefix = MidiTake::default();
    }
    for (take_idx, take) in clip.takes.iter_mut().enumerate() {
        if take_idx == active {
            continue;
        }
        if let Some(prefix) = clip.trimmed_takes.get_mut(take_idx) {
            repair_notes(&mut take.notes, &mut prefix.notes, ids);
            repair_control_points(&mut prefix.control_events, ids);
        } else {
            repair_notes(&mut take.notes, &mut [], ids);
        }
        repair_control_points(&mut take.control_events, ids);
    }
    if clip.takes.is_empty() {
        clip.active_take = 0;
    } else {
        // The clip's visible notes are authoritative (every edit
        // path mutates them, not the takes): write them back into
        // the active take so edits survive a save/reload instead
        // of being overwritten by the stale take snapshot.
        clip.takes[active].notes = clip.notes.clone();
        clip.takes[active].control_events = clip.control_events.clone();
    }
}

fn repair_audio_clip(
    audio_clip: &mut AudioClip,
    ids: &mut IdRepairer,
    loaded_format: u32,
    tempo: &TempoMap,
) {
    ids.repair(&mut audio_clip.id);
    audio_clip
        .recording_gaps
        .retain(|&(a, b)| a.is_finite() && b.is_finite() && a >= 0. && b > a);
    audio_clip.recording_gaps.truncate(4096);
    audio_clip.length_ticks = audio_clip.length_ticks.max(1);
    audio_clip.pitch_semitones = audio_clip.pitch_semitones.clamp(-24, 24);
    audio_clip.detune_cents = if audio_clip.detune_cents.is_finite() {
        audio_clip.detune_cents.clamp(-100.0, 100.0)
    } else {
        0.0
    };
    if audio_clip.color.is_some_and(|c| c >= TRACK_COLOR_COUNT) {
        audio_clip.color = None;
    }
    audio_clip.loop_length_ticks = audio_clip.loop_length_ticks.filter(|&cycle| cycle > 0);
    audio_clip.source_window_secs = audio_clip
        .source_window_secs
        .filter(|s| s.is_finite() && *s > 0.0);
    audio_clip.unwarped_take_window = audio_clip
        .unwarped_take_window
        .filter(|(follow, secs)| secs.is_finite() && (*secs > 0.0 || (!follow && *secs == 0.0)));
    if loaded_format < 2 {
        migrate_full_span_loop_window(audio_clip, tempo);
    }
    if audio_clip.follow_tempo && audio_clip.source_window_secs.is_none() {
        audio_clip.source_window_secs = Some(audio_clip.source_duration_secs(tempo));
    }
    audio_clip.offset_secs = sanitize_offset_secs(audio_clip.offset_secs);
    audio_clip.gain = sanitize_audio_clip_gain(audio_clip.gain);
    audio_clip.clamp_fades();
    repair_audio_takes(audio_clip);
    repair_warp_markers(audio_clip, tempo);
}

/// Canonical loop window is one cycle. Projects written before that
/// invariant (format < 2) could store the whole arranged span for looped
/// clips; detect that shape (window matches the full span, not one cycle)
/// and divide by repetitions. A one-time migration: never second-guess
/// files written under the invariant.
fn migrate_full_span_loop_window(audio_clip: &mut AudioClip, tempo: &TempoMap) {
    if audio_clip.looped
        && let Some(duration) = audio_clip.source_window_secs
    {
        let cycle = audio_clip.loop_cycle_ticks();
        if cycle > 0 && audio_clip.length_ticks > cycle {
            let reps = audio_clip.length_ticks as f64 / cycle as f64;
            let cycle_secs = tempo.tick_to_seconds(audio_clip.start_tick.saturating_add(cycle))
                - tempo.tick_to_seconds(audio_clip.start_tick);
            let total_secs = tempo.tick_to_seconds(audio_clip.end_tick())
                - tempo.tick_to_seconds(audio_clip.start_tick);
            if (duration - total_secs).abs() < 1e-6
                && (duration - cycle_secs).abs() >= 1e-6
                && reps > 1.0
            {
                audio_clip.source_window_secs = Some(duration / reps);
            }
        }
    }
}

fn repair_audio_takes(audio_clip: &mut AudioClip) {
    let has_file = |take: &AudioTake| !take.file_path.trim().is_empty();
    // The clip knows the active take's file even where the take lost it.
    if let Some(take) = audio_clip.takes.get_mut(audio_clip.active_take)
        && !has_file(take)
    {
        take.file_path.clone_from(&audio_clip.file_path);
    }
    // Follow the active take to its place among those that are left.
    audio_clip.active_take = audio_clip
        .takes
        .iter()
        .take(audio_clip.active_take)
        .filter(|take| has_file(take))
        .count();
    audio_clip.takes.retain(has_file);
    for take in &mut audio_clip.takes {
        take.offset_secs = sanitize_offset_secs(take.offset_secs);
        take.recording_gaps
            .retain(|&(a, b)| a.is_finite() && b.is_finite() && a >= 0. && b > a);
        take.recording_gaps.truncate(4096);
    }
    if audio_clip.takes.is_empty() {
        audio_clip.active_take = 0;
    } else {
        // Clip fields are authoritative (trims/relinks edit them);
        // mirror them into the active take rather than the reverse.
        audio_clip.active_take = audio_clip.active_take.min(audio_clip.takes.len() - 1);
        let active = audio_clip.active_take;
        audio_clip.takes[active].file_path = audio_clip.file_path.clone();
        audio_clip.takes[active].offset_secs = audio_clip.offset_secs;
        audio_clip.takes[active].recording_errors = audio_clip.recording_errors;
        audio_clip.takes[active]
            .recording_gaps
            .clone_from(&audio_clip.recording_gaps);
        // Older loop recordings stored file-wide diagnostics only on the
        // clip, while all passes were offsets into one continuous WAV.
        // Backfill missing fields from an unambiguous same-file donor.
        // The current writer also stores these diagnostics on each pass.
        // Never copy diagnostics from a different recording or overwrite
        // explicitly nonempty/conflicting metadata.
        #[derive(Default)]
        struct Diagnostics {
            gaps: Option<Vec<(f64, f64)>>,
            errors: Option<u64>,
            conflicting_gaps: bool,
            conflicting_errors: bool,
        }
        let mut by_file = std::collections::HashMap::<String, Diagnostics>::new();
        for take in &audio_clip.takes {
            let d = by_file.entry(take.file_path.clone()).or_default();
            if !take.recording_gaps.is_empty() {
                if let Some(known) = &d.gaps {
                    d.conflicting_gaps |= known != &take.recording_gaps;
                } else {
                    d.gaps = Some(take.recording_gaps.clone());
                }
            }
            if take.recording_errors != 0 {
                if let Some(known) = d.errors {
                    d.conflicting_errors |= known != take.recording_errors;
                } else {
                    d.errors = Some(take.recording_errors);
                }
            }
        }
        for take in &mut audio_clip.takes {
            if let Some(d) = by_file.get(&take.file_path) {
                if take.recording_gaps.is_empty()
                    && !d.conflicting_gaps
                    && let Some(known) = &d.gaps
                {
                    take.recording_gaps.clone_from(known);
                }
                if take.recording_errors == 0
                    && !d.conflicting_errors
                    && let Some(known) = d.errors
                {
                    take.recording_errors = known;
                }
            }
        }
        // An earlier application may already have selected and saved a
        // pass after losing its metadata; recover that active mirror too.
        audio_clip
            .recording_gaps
            .clone_from(&audio_clip.takes[active].recording_gaps);
        audio_clip.recording_errors = audio_clip.takes[active].recording_errors;
    }
}

/// Warp markers are clip-relative pins into the *source file*: validate
/// them only after `offset_secs`/`source_window_secs` are sanitized,
/// against the resulting source window.
fn repair_warp_markers(audio_clip: &mut AudioClip, tempo: &TempoMap) {
    let marker_window = if audio_clip.looped {
        audio_clip.loop_cycle_ticks()
    } else {
        audio_clip.length_ticks
    }
    .max(1);
    let source_start = audio_clip.offset_secs;
    let source_end = source_start + audio_clip.source_duration_secs(tempo);
    audio_clip.warp_markers.retain(|m| {
        m.source_secs.is_finite()
            && m.source_secs > source_start
            && m.source_secs < source_end
            && m.offset_ticks < marker_window
    });
    audio_clip.warp_markers.sort_by_key(|m| m.offset_ticks);
    let mut last: Option<WarpMarker> = None;
    audio_clip.warp_markers.retain(|m| {
        let keep = last.is_none_or(|prev| {
            m.offset_ticks > prev.offset_ticks && m.source_secs > prev.source_secs
        });
        if keep {
            last = Some(*m);
        }
        keep
    });
}

/// Drops invalid plug-ins, folds the legacy single effect into the chain,
/// and drops parameter lanes whose plug-in is gone. Returns how many lanes
/// were stripped.
fn repair_track_plugins(track: &mut Track) -> usize {
    if track
        .clap_instrument
        .as_ref()
        .is_some_and(|c| !c.is_valid())
    {
        track.clap_instrument = None;
    }
    if let Some(legacy) = track.legacy_clap_effect.take() {
        track.clap_effects.insert(0, legacy);
    }
    track.clap_effects.retain(ClapPluginConfig::is_valid);
    track.clap_effects.truncate(MAX_TRACK_EFFECTS);
    let effects = track.clap_effects.len();
    let has_instrument = track.clap_instrument.is_some();
    let instrument_uid = track.clap_instrument.as_ref().map(|cfg| cfg.uid);
    let effect_uids: Vec<u64> = track.clap_effects.iter().map(|cfg| cfg.uid).collect();
    let param_lanes_before = track.param_automation.len();
    let mut seen = Vec::new();
    track.param_automation.retain(|p| {
        let slot_exists = if p.plugin_uid != 0 {
            true
        } else if p.slot == 0 {
            has_instrument
        } else {
            usize::from(p.slot) <= effects
        };
        let uid_exists = p.plugin_uid == 0
            || instrument_uid == Some(p.plugin_uid)
            || effect_uids.contains(&p.plugin_uid);
        let key = (p.slot, p.param_id);
        let keep = slot_exists
            && uid_exists
            && p.min.is_finite()
            && p.max.is_finite()
            && p.max >= p.min
            && !seen.contains(&key);
        if keep {
            seen.push(key);
        }
        keep
    });
    track.param_automation.truncate(MAX_PARAM_LANES);
    let stripped = param_lanes_before - track.param_automation.len();
    for param in &mut track.param_automation {
        param.lane.sanitize(0.0..=1.0);
    }
    stripped
}

/// Frozen tracks cannot record; return and group buses carry no clips or
/// instrument of their own (returns take input from sends only, so they
/// also have no sends).
fn apply_track_kind_rules(track: &mut Track) {
    if track.is_frozen() {
        track.armed = false;
    }
    if track.is_return() {
        // Returns take their input from sends only.
        track.clips.clear();
        track.audio_clips.clear();
        track.take_versions = Default::default();
        track.frozen = None;
        track.clap_instrument = None;
        track.armed = false;
        track.sends.clear();
        track.send_automation.clear();
    }
    if track.is_vca() {
        // A VCA is a fader only: no audio, routing, plug-ins or solo. Its
        // mute and volume (and volume lane) scale its members.
        track.clips.clear();
        track.audio_clips.clear();
        track.take_versions = Default::default();
        track.frozen = None;
        track.clap_instrument = None;
        track.clap_effects.clear();
        track.armed = false;
        track.solo = false;
        track.sends.clear();
        track.send_automation.clear();
        track.param_automation.clear();
        track.pan_automation = AutomationLane::default();
        track.modulators.clear();
        track.note_fx.clear();
        track.output_bus = None;
        track.hardware_output = None;
        track.vca = None;
    }
    if track.is_group() {
        // Groups sum member outputs; they carry no clips of their own
        // (inserts and sends stay).
        track.clips.clear();
        track.audio_clips.clear();
        track.take_versions = Default::default();
        track.frozen = None;
        track.clap_instrument = None;
        track.armed = false;
    }
}
