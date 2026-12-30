//! Building an [`AudioEngine`] from a project and its read-only accessors.

use super::*;

impl AudioEngine {
    /// Creates a single-track engine pre-initialized with Track 1 (`initial_sequence`).
    #[must_use]
    pub fn new(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
    ) -> (Self, EngineChannels) {
        let mut engine_and_ch =
            Self::create_empty(sample_rate, initial_sequence, loop_region, false);
        engine_and_ch.0.mixer.upsert_track_immediate(TrackParams {
            track_id: 1,
            frozen: false,
            patch: SynthPatch::default(),
            volume: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            filter: FilterParams::default(),
        });
        engine_and_ch.0.mixer.snap_all_gains();
        engine_and_ch
    }

    /// Creates a multi-track engine populated directly from `project` with no audio clips.
    #[must_use]
    pub fn from_project(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::from_project_with_audio(sample_rate, project, AudioClipSchedule::default())
    }

    /// Live-playback engine from `project`: its plug-in delay compensation
    /// lines start empty and grow on demand (answer
    /// [`EngineChannels::delay_grow_rx`]), instead of preallocating the
    /// worst case for all 128 channels.
    #[must_use]
    pub fn from_project_live(sample_rate: u32, project: &Project) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, AudioClipSchedule::default(), true)
    }

    /// Creates a multi-track engine populated from `project` and an initial `audio_schedule`.
    /// Delay lines are preallocated, so offline renders compensate fully
    /// from the first sample.
    #[must_use]
    pub fn from_project_with_audio(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
    ) -> (Self, EngineChannels) {
        Self::build_from_project(sample_rate, project, audio_schedule, false)
    }

    pub(super) fn build_from_project(
        sample_rate: u32,
        project: &Project,
        audio_schedule: AudioClipSchedule,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sequence = project.compile_sequence();
        let (mut engine, channels) = Self::create_empty(
            sample_rate,
            sequence,
            project.transport.loop_region,
            growable,
        );

        let initial_armed = project
            .tracks
            .iter()
            .find(|t| {
                t.armed
                    && t.monitor_input
                    && t.input_source == daw_core::TrackInputSource::Midi
                    && t.accepts_clips()
            })
            .map_or(0, |t| t.id);
        engine
            .armed_track_id
            .store(initial_armed, Ordering::Relaxed);

        let _ = engine.sequencer.swap_tempo_map(project.tempo_map());
        engine.mixer.signature = project.signature_map();
        let mv = sanitize_volume(project.master_volume);
        engine.current_master_gain = mv;
        engine.target_master_gain = mv;
        engine.mixer.audio_clips =
            AudioClips::Prepared(Box::new(PreparedAudioClips::new(audio_schedule)));

        for track in project.tracks.iter().take(MAX_TRACKS) {
            engine.mixer.upsert_track_immediate(TrackParams {
                track_id: track.id,
                frozen: track.is_frozen(),
                patch: track.patch,
                volume: track.volume,
                pan: track.pan,
                muted: track.muted,
                solo: track.solo,
                filter: track.filter,
            });
            let (kind, output_bus, hardware_output, sends) = track.routing();
            engine
                .mixer
                .set_routing(track.id, kind, output_bus, hardware_output, sends);
            engine.mixer.set_vca(track.id, track.vca);
            engine.mixer.set_utility(
                track.id,
                track.input_trim_db,
                track.phase_invert,
                track.stereo_width,
            );
            engine
                .mixer
                .set_modulators(track.id, &track.fixed_modulators());
            engine.mixer.set_note_fx(track.id, &track.fixed_note_fx());
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                // MIDI routing is part of the project, not UI-only state:
                // a rebuilt/offline engine must hear the same port channels
                // and armed live track as the live one.
                slot.midi_in_channel = track.midi_input_channel.map(|c| c.min(15));
                slot.midi_out_channel = track.midi_output_channel.min(15);
                slot.midi_armed = track.armed
                    && track.monitor_input
                    && track.input_source == daw_core::TrackInputSource::Midi
                    && track.accepts_clips();
            }
        }
        // Activation creates fresh note-FX clocks. Tick-zero notes schedule
        // their first arp step before the first modulation block runs.
        engine
            .mixer
            .sync_note_fx_tempo(sample_rate, engine.sequencer.bpm());
        engine.master_mono = project.master_mono;
        engine.master_mono_current = if project.master_mono { 1.0 } else { 0.0 };
        // Snap utility currents to targets so a fresh project starts exact.
        for track in &project.tracks {
            if let Some(slot) = engine.mixer.find_slot_mut(track.id) {
                slot.util_trim_current = slot.util_trim_target;
                slot.util_phase_current = slot.util_phase_target;
                slot.util_width_current = slot.util_width_target;
            }
        }
        // Start on the automated values so the first block doesn't fade from the faders.
        let sequencer = &engine.sequencer;
        engine
            .mixer
            .apply_automation(sequencer.automation(), |delay| {
                sequencer.tick_delayed_by(delay)
            });
        engine.mixer.snap_all_gains();
        // Start on the automated master value so the first block doesn't
        // fade from the static fader, but keep the static fader as the
        // target: clearing the lane must return to `master_volume`, not to
        // the automation value latched at tick 0.
        if let Some(value) = daw_core::automation_value(
            sequencer.master_volume_automation(),
            sequencer.tick_delayed_by(engine.output_latency_frames() as u64),
        ) {
            let mv = sanitize_volume(value);
            engine.current_master_gain = mv;
            engine.auto_master_volume = Some(mv);
        }

        engine.publish_telemetry(0.0, 0.0, monotonic_ns());
        (engine, channels)
    }

    fn create_empty(
        sample_rate: u32,
        initial_sequence: SequenceData,
        loop_region: LoopRegion,
        growable: bool,
    ) -> (Self, EngineChannels) {
        let sample_rate = sample_rate.max(1);
        let (delay_grow_tx, delay_grow_rx) = RingBuffer::new(MAX_TRACKS * DELAY_LINE_MAX.len());
        let (cmd_tx, cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let mut midi_in_pairs = Vec::with_capacity(MAX_MIDI_IN_PORTS);
        for _ in 0..MAX_MIDI_IN_PORTS {
            midi_in_pairs.push(RingBuffer::<TaggedMidiEvent>::new(RING_CAPACITY));
        }
        let (midi_in_tx_vec, midi_in_rx_vec): (Vec<_>, Vec<_>) = midi_in_pairs.into_iter().unzip();
        let midi_in_txs: [Producer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_tx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one producer per MIDI input port"));
        let midi_in_rxs: [Consumer<TaggedMidiEvent>; MAX_MIDI_IN_PORTS] = midi_in_rx_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("one consumer per MIDI input port"));
        let (midi_out_tx, midi_out_rx) = RingBuffer::new(RING_CAPACITY);
        let (garbage_tx, garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_cmd_tx, clap_cmd_rx) = RingBuffer::new(RING_CAPACITY);
        let (clap_garbage_tx, clap_garbage_rx) = RingBuffer::new(RING_CAPACITY);
        let (monitor_garbage_tx, monitor_garbage_rx) = RingBuffer::new(8);
        // One hardware event normally maps to one control: let a busy UI
        // retain at least the aggregate capacity of all of its raw input rings.
        let (midi_control_tx, midi_control_rx) =
            RingBuffer::new(MAX_MIDI_IN_PORTS * crate::midi_in::RECORD_RING_CAPACITY);
        let armed_track_id = Arc::new(AtomicU64::new(1));
        let sequencer = Sequencer::new(sample_rate, initial_sequence, loop_region);
        let telemetry = Arc::new(SharedTelemetry::new(
            sample_rate,
            sequencer.bpm(),
            sequencer.is_loop_enabled(),
        ));

        let engine = Self {
            cues: Default::default(),
            sequencer,
            mixer: TrackMixer::new(sample_rate, midi_out_tx, growable, Arc::clone(&telemetry)),
            sample_rate,
            sample_position: 0,
            current_master_gain: 0.8,
            target_master_gain: 0.8,
            auto_master_volume: None,
            master_mono: false,
            master_mono_current: 0.0,
            output_soft_clip: true,
            include_hardware_monitor: true,
            output_test: None,
            clap_swaps_per_callback: MAX_CLAP_SWAPS_PER_CALLBACK,
            clap_commands_per_callback: 256,
            command_budget: 1024,
            midi_event_budget: 1024,
            gain_smooth_coeff: compute_gain_smooth_coeff(sample_rate),
            scratch_left: vec![0.0; MAX_BLOCK_FRAMES],
            scratch_right: vec![0.0; MAX_BLOCK_FRAMES],
            cmd_rx,
            midi_in_rxs,
            midi_control: MidiControlMap::new(),
            midi_control_tx,
            midi_control_rejected: 0,
            armed_track_id: Arc::clone(&armed_track_id),
            explicit_midi_arming: false,
            midi_held: vec![[SlotMask::EMPTY; MIDI_SOURCES]; 128].into_boxed_slice(),
            live_damper: [SlotMask::EMPTY; MIDI_SOURCES],
            telemetry: Arc::clone(&telemetry),
            garbage_tx,
            garbage_overflow: std::array::from_fn(|_| None),
            clap_cmd_rx,
            clap_garbage_tx,
            clap_garbage_overflow: std::array::from_fn(|_| None),
            monitor_garbage_tx,
            last_block_frames: 0,
            loudness: Box::new(crate::loudness::LoudnessMeter::new(sample_rate)),
            loudness_was_playing: false,
            preview_gain: 0.5,
            preview: None,
            preview_pos: 0.0,
            preview_active: false,
            delay_grow_tx,
        };

        let channels = EngineChannels {
            cmd_tx,
            midi_in_txs,
            midi_out_rx,
            armed_track_id,
            telemetry,
            garbage_rx,
            clap_cmd_tx,
            clap_garbage_rx,
            monitor_garbage_rx,
            delay_grow_rx,
            midi_control_rx,
        };
        (engine, channels)
    }

    /// Monotonic count of audio frames rendered since engine creation.
    #[must_use]
    pub const fn sample_position(&self) -> u64 {
        self.sample_position
    }

    /// Current sequencer playhead sample position.
    #[must_use]
    pub const fn playhead_sample(&self) -> u64 {
        self.sequencer.playhead_sample()
    }

    /// Longest active plug-in chain in samples, including the compensation on other tracks.
    /// Track ids the mixer currently holds (any slot order). Diagnostic and
    /// test helper for UI/engine consistency checks; allocates, so never
    /// call it from the audio callback.
    #[must_use]
    pub fn mixer_track_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .mixer
            .channels
            .iter()
            .filter(|slot| slot.in_use)
            .map(|slot| slot.track_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// End-of-range query on the offline render thread; never touches the live callback.
    pub(crate) fn pending_synth_tails(&self, ids: &[u64]) -> std::collections::HashMap<u64, u64> {
        self.mixer
            .channels
            .iter()
            .filter(|slot| slot.in_use && !slot.frozen && ids.contains(&slot.track_id))
            .filter_map(|slot| {
                let frames = slot.synth.pending_release_frames();
                (frames > 0).then_some((slot.track_id, frames))
            })
            .collect()
    }

    pub(crate) fn processed_local_tail(
        &mut self,
        track_id: u64,
        role: ClapPluginRole,
    ) -> Option<u32> {
        self.mixer.clap_rack.processed_local_tail(track_id, role)
    }

    pub fn output_latency_frames(&self) -> usize {
        self.mixer.total_latency() + self.mixer.master_latency()
    }

    /// Whether some plug-in chain exceeds max latency compensation (so it
    /// plays late). Used by offline export to flag capped renders.
    pub(crate) fn latency_capped(&self) -> bool {
        self.mixer.latency_capped() || self.mixer.master_latency_capped()
    }

    /// First active (non-bypassed) plug-in that failed to start
    /// processing or errored from `process`, as `(track_id, plugin_id)`.
    /// Offline export fails the render on this instead of writing
    /// passthrough/silence audio from a dead plug-in.
    pub(crate) fn failed_plugin(&self) -> Option<(u64, String)> {
        self.mixer.clap_rack.first_failed_plugin()
    }

    #[cfg(test)]
    pub(crate) fn test_sidechain_source(&self, track_id: u64, index: usize) -> u64 {
        self.mixer.clap_rack.sidechain_source(track_id, index)
    }

    /// Whether the CLAP node mounted at `(track_id, role)` runs isolated.
    #[must_use]
    pub fn is_clap_node_isolated(&self, track_id: u64, role: ClapPluginRole) -> bool {
        self.mixer.clap_rack.is_node_isolated(track_id, role)
    }

    /// Total plug-in latency along the longest path, measured with a
    /// zero stale-tap term so it depends only on plug-in latencies (and
    /// partition-independent sidechain main delays), never on render
    /// partitioning. Offline export compares this across chunks to catch
    /// plug-ins changing latency mid-render without tripping on
    /// sub-slice-length variation in cross-pass sidechain timing.
    pub(crate) fn stable_plugin_latency(&self) -> usize {
        self.mixer.path_latencies_with_stale(0).master as usize + self.mixer.master_latency()
    }

    /// Total active synth voices across all track channels.
    #[must_use]
    pub fn active_voice_count(&self) -> u16 {
        self.mixer.active_voice_count()
    }

    /// Renders interleaved `f32` audio into `output`.
    ///
    /// Strictly real-time safe: performs zero heap allocations, zero deallocations,
    /// zero locks, and zero logging.
    pub fn render_interleaved_f32(&mut self, output: &mut [f32], channels: usize) {
        self.render_interleaved_with(output, channels, |s| s);
    }

    /// Offline renders only: apply every queued plug-in swap at once, so all
    /// plug-ins are mounted before the first rendered frame.
    pub(crate) fn disable_clap_swap_budget(&mut self) {
        self.mixer.offline_sidechains = true;
        self.clap_swaps_per_callback = usize::MAX;
        self.clap_commands_per_callback = usize::MAX;
        self.command_budget = usize::MAX;
        self.midi_event_budget = usize::MAX;
    }

    /// A printed master may contain sends/detectors from tracks routed
    /// directly to hardware, but never the direct monitor signals.
    pub(crate) fn exclude_hardware_monitor(&mut self) {
        self.include_hardware_monitor = false;
    }

    /// Preserve pre-master headroom for floating-point track renders.
    pub(crate) fn disable_output_soft_clip(&mut self) {
        self.output_soft_clip = false;
    }

    /// Offline stem renders: select the nodes whose output replaces the
    /// master mix, and take the master bus out of the path (unity gain,
    /// no built-in delay/reverb/inserts, no metronome).
    pub(crate) fn set_stem_taps(&mut self, track_ids: &[u64]) {
        self.mixer.set_stem_taps(track_ids);
        if self.mixer.stem_taps_active() {
            self.target_master_gain = 1.0;
            self.current_master_gain = 1.0;
            self.auto_master_volume = None;
            // Stems are never folded by the mix-only compatibility check.
            // Snap the smoother so the first block does not ramp down from
            // the full mix's mono state.
            self.master_mono_current = 0.0;
        }
    }

    /// Offline stem renders: by default (`respect_solo == false`) force the
    /// tapped nodes and their dependencies audible and clear solo so user
    /// stem exports isolate the requested tracks. Diagnostic bus taps pass
    /// `respect_solo == true` so solo-excluded members are not reintroduced.
    pub(crate) fn prepare_stem_render(
        &mut self,
        taps: &[u64],
        audible: &[u64],
        respect_solo: bool,
    ) {
        self.set_stem_taps(taps);
        for slot in &mut self.mixer.channels {
            if !slot.in_use {
                continue;
            }
            if !respect_solo {
                slot.solo = false;
            }
            if !audible.contains(&slot.track_id) {
                // Not part of the tapped closure: keep it out of the render
                // entirely, matching the old filtered-project stem path.
                slot.muted = true;
                slot.sends = [(0, 0.0, false); MAX_RETURNS];
                continue;
            }
            // Only a directly selected isolated export overrides project mute.
            if !respect_solo && taps.contains(&slot.track_id) {
                slot.muted = false;
            }
        }
        // Unmuting must not fade in from the build-time gate: snap the
        // smoothers so the first block already renders the intended level.
        self.mixer.snap_all_gains();
    }
}
