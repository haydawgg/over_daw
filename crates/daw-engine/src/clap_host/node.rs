//! An activated audio node: activation, isolation, bypass and parameter events.

use super::*;

impl ClapAudioNode {
    /// Activates `instance`, starts its audio processor, and pre-allocates all RT buffers.
    pub fn activate_from_instance(
        instance: &mut PluginInstance<OverDawClapHost>,
        role: ClapPluginRole,
        plugin_id: String,
        plugin_name: String,
        sample_rate: u32,
        max_frames: usize,
    ) -> Result<Self, ClapHostError> {
        let max_frames = max_frames.max(1);
        let (input_layout, output_layout, clap_notes, midi_notes) =
            inspect_plugin_capabilities(instance, role)?;
        let config = PluginAudioConfiguration {
            sample_rate: f64::from(sample_rate.max(1)),
            min_frames_count: 1,
            max_frames_count: max_frames as u32,
        };

        let mut stopped = instance
            .activate(|_, _| OverDawAudioProcessorHandler::default(), config)
            .map_err(|err| ClapHostError::ActivationFailed(err.to_string()))?;
        let latency_ext =
            instance.access_shared_handler(|handler| handler.latency.get().copied().flatten());
        let latency_samples =
            latency_ext.map_or(0, |latency| latency.get(&instance.plugin_handle()));
        if latency_samples as usize > MAX_PLUGIN_LATENCY {
            instance.deactivate(stopped);
            return Err(ClapHostError::LatencyTooHigh(latency_samples));
        }
        instance.access_handler(|handler| {
            handler.latency_changed.store(false, Ordering::Release);
            handler
                .ports_rescan_requested
                .store(false, Ordering::Release);
        });
        let param_specs = collect_param_specs(instance);
        let tail_frames = query_tail_frames(instance, &mut stopped);

        let params = instance.access_shared_handler(|h| h.params.get().copied().flatten());
        Ok(Self::new_processor(
            AudioInstance::Local(PluginAudioProcessor::Stopped(stopped)),
            role,
            plugin_id,
            plugin_name,
            max_frames,
            latency_samples,
            tail_frames,
            param_specs,
            params,
            clap_notes,
            midi_notes,
            &input_layout,
            &output_layout,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_processor(
        processor: AudioInstance,
        role: ClapPluginRole,
        plugin_id: String,
        plugin_name: String,
        max_frames: usize,
        latency_samples: u32,
        tail_frames: u32,
        param_specs: Vec<(u32, f64, f64, f64, bool)>,
        params: Option<PluginParams>,
        clap_notes: bool,
        midi_notes: bool,
        input_layout: &[(usize, bool)],
        output_layout: &[(usize, bool)],
    ) -> Self {
        let in_map = PortMap::of(input_layout, true);
        let out_map = PortMap::of(output_layout, false);
        let inputs: Vec<usize> = input_layout.iter().map(|&(channels, _)| channels).collect();
        let outputs: Vec<usize> = output_layout
            .iter()
            .map(|&(channels, _)| channels)
            .collect();

        let allocate = |ports: &[usize]| {
            ports
                .iter()
                .map(|&count| vec![vec![0.0; max_frames]; count])
                .collect()
        };
        let in_bufs = allocate(&inputs);
        let out_bufs = allocate(&outputs);
        let input_ports = AudioPorts::with_capacity(inputs.iter().sum::<usize>() + 1, inputs.len());
        let output_ports =
            AudioPorts::with_capacity(outputs.iter().sum::<usize>() + 1, outputs.len());
        let instance_id = NEXT_CLAP_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        Self {
            meter: Default::default(),
            instance_id,
            plugin_id,
            plugin_name,
            role,
            bypassed: false,
            latency_samples: latency_samples as usize,
            tail_frames,
            param_specs,
            params,
            param_pending: false,
            plugin_param_output: false,
            supports_clap_notes: clap_notes,
            supports_midi_notes: midi_notes,
            max_frames,
            processor,
            start_failed: false,
            input_ports,
            output_ports,
            in_bufs,
            out_bufs,
            in_map,
            out_map,
            input_events: EventBuffer::with_capacity(CLAP_EVENT_CAPACITY),
            steady_time: 0,
            held_seq_notes: [None; MAX_HELD_SEQ_NOTES],
            sequencer_channels: 0,
            next_clap_note_id: 0,
            midi_channel: 0,
            isolated: None,
            iso_events: crate::plugin_isolation::Events::new(),
            dropped_mirror_events: 0,
            iso_manual: [(0, 0.0); ISO_MANUAL_MEMORY],
            iso_manual_len: 0,
            iso_edit_stall: 0,
            iso_scratch_l: vec![0.0; max_frames],
            iso_scratch_r: vec![0.0; max_frames],
            iso_silence: vec![0.0; max_frames],
        }
    }

    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    #[must_use]
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    #[must_use]
    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    #[must_use]
    pub const fn role(&self) -> ClapPluginRole {
        self.role
    }

    #[must_use]
    pub const fn is_bypassed(&self) -> bool {
        self.bypassed
    }

    /// Tail length reported by the plug-in's CLAP `tail` extension at
    /// activation, normalized to at most [`CLAP_INFINITE_TAIL`].
    #[must_use]
    pub const fn tail_frames(&self) -> u32 {
        self.tail_frames
    }

    /// Latency the mixer must compensate for. A bypassed node and a node
    /// whose `start_processing` failed pass audio through undelayed, so
    /// they report none — otherwise every other track would keep being
    /// delayed for a plug-in that no longer processes.
    /// The plug-in's own latency from its activation, whatever its state.
    pub(crate) fn plugin_latency(&self) -> u32 {
        self.latency_samples as u32
    }

    pub(crate) fn latency(&self) -> usize {
        if self.bypassed || self.start_failed {
            0
        } else if let Some(backend) = &self.isolated {
            if backend.crashed() {
                0
            } else if backend.process_failed() {
                backend.ring_latency() as usize
            } else {
                backend.total_latency() as usize
            }
        } else {
            self.latency_samples
        }
    }

    /// Tail of the actual local processor after automation has run. An isolated
    /// shadow has not rendered this audio, so let its controller report instead.
    pub(crate) fn processed_local_tail(&mut self) -> Option<u32> {
        if self.is_isolated() {
            return None;
        }
        let AudioInstance::Local(processor) = &mut self.processor else {
            return None;
        };
        let extension = processor.access_shared_handler(|h| h.tail.get().copied().flatten())?;
        Some(
            extension
                .get(&processor.plugin_handle())
                .to_raw()
                .min(CLAP_INFINITE_TAIL),
        )
    }

    /// Whether this node delegates audio to an out-of-process host.
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        #[cfg(plugin_bridge)]
        if matches!(self.processor, AudioInstance::Remote(_)) {
            return true;
        }
        self.isolated.is_some()
    }

    /// Moves audio processing into a child `overdaw-plugin-host` process
    /// for this instance. The in-process instance stays loaded (shadow)
    /// for parameter enumeration. Its native editor is unavailable.
    /// Blocking (bounded handshake); call at mount time only.
    pub fn isolate(
        &mut self,
        bundle_path: &Path,
        sample_rate: u32,
        initial_state: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let processor = match &self.processor {
            AudioInstance::Local(p) => p,
            #[cfg(plugin_bridge)]
            AudioInstance::Remote(_) => return Ok(()),
            // Already in its child since load.
            AudioInstance::Child(_) => return Ok(()),
        };
        if self.isolated.is_some() {
            return Ok(());
        }
        let init = crate::child_host::ChildInit {
            bundle_path: bundle_path.to_string_lossy().into_owned(),
            plugin_id: self.plugin_id.clone(),
            plugin_name: self.plugin_name.clone(),
            role: self.role,
            sample_rate,
            max_frames: self.max_frames as u32,
            midi_channel: self.midi_channel,
            state: initial_state,
        };
        let backend = crate::child_host::spawn_isolated_node(&init, 256)?;
        processor.access_shared_handler(|h| h.set_child_state(backend.state.clone()));
        self.isolated = Some(backend);
        // The child starts unbypassed; sync an already-bypassed node so
        // its first forwarded block starts from the same state.
        if self.bypassed {
            self.mirror_isolation_event(
                crate::plugin_isolation::EVENT_BYPASS,
                0,
                1,
                0,
                0.0,
                None,
                None,
            );
        }
        Ok(())
    }

    /// `(audio input channels, audio output channels, takes notes, sidechain channels)` as the
    /// child host reports them in its INIT descriptor.
    pub(crate) fn child_io(&self) -> (u8, u8, bool, u8) {
        let channels = |map: PortMap, bufs: &[Vec<Vec<f32>>]| match map.main {
            None => 0,
            Some(_) if map.right.is_some() => 2,
            Some(main) => bufs[main].len().min(2) as u8,
        };
        (
            channels(self.in_map, &self.in_bufs),
            channels(self.out_map, &self.out_bufs),
            self.supports_clap_notes || self.supports_midi_notes,
            self.in_map
                .sidechain
                .map_or(0, |port| self.in_bufs[port].len().min(2) as u8),
        )
    }

    /// Reads (and clears) the plug-in-emitted-parameter-output flag.
    /// Used by the child host after each processed block.
    pub(crate) fn take_plugin_param_output(&mut self) -> bool {
        std::mem::take(&mut self.plugin_param_output)
    }

    /// Mirrors one queued event into the isolated child's event stream
    /// (no-op unless isolated; fixed-capacity, allocation-free).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mirror_isolation_event(
        &mut self,
        kind: u32,
        sample_offset: u32,
        a: u32,
        b: u32,
        value: f64,
        note_id: Option<u64>,
        channel: Option<u8>,
    ) {
        if self.isolated.is_some() {
            let dropped = self
                .iso_events
                .push(crate::plugin_isolation::IsolationEvent {
                    sample_offset,
                    kind,
                    a,
                    b,
                    value,
                    note_id,
                    channel,
                });
            self.dropped_mirror_events = self.dropped_mirror_events.saturating_add(dropped);
        }
    }

    fn remember_manual_edit(&mut self, param_id: u32, value: f64) {
        let len = self.iso_manual_len;
        if let Some(slot) = self.iso_manual[..len]
            .iter_mut()
            .find(|(id, _)| *id == param_id)
        {
            slot.1 = value;
        } else if len < ISO_MANUAL_MEMORY {
            self.iso_manual[len] = (param_id, value);
            self.iso_manual_len += 1;
        } else {
            // Full: drop the oldest. Re-sending fewer knobs only delays
            // acknowledgement until the user next touches one of them.
            self.iso_manual.copy_within(1.., 0);
            self.iso_manual[ISO_MANUAL_MEMORY - 1] = (param_id, value);
        }
    }

    /// Called once per isolated block, before its events are sent. Forgets
    /// acknowledged hand edits; after [`ISO_EDIT_RESEND_BLOCKS`] blocks with
    /// one still pending, sends the remembered values again under a new edit
    /// number (setting a parameter to its current value is harmless).
    pub(super) fn resend_lost_manual_edits(&mut self) {
        let pending = self
            .isolated
            .as_ref()
            .is_some_and(|backend| !backend.state.crashed() && backend.state.edit_pending());
        if !pending {
            self.iso_manual_len = 0;
            self.iso_edit_stall = 0;
            return;
        }
        self.iso_edit_stall = self.iso_edit_stall.saturating_add(1);
        if self.iso_edit_stall < ISO_EDIT_RESEND_BLOCKS {
            return;
        }
        self.iso_edit_stall = 0;
        for index in 0..self.iso_manual_len {
            let (param_id, value) = self.iso_manual[index];
            if !self.accepts_isolated_param(param_id, true) {
                break;
            }
            let edit_sequence = self
                .isolated
                .as_ref()
                .map_or(0, crate::child_host::IsolatedBackend::begin_edit);
            self.mirror_isolation_event(
                crate::plugin_isolation::EVENT_PARAM,
                0,
                param_id,
                edit_sequence,
                value,
                None,
                None,
            );
        }
    }

    // A rejected value must not advance begin_edit or be marked as sent
    // by the automation cache. The child cannot acknowledge a lost edit.
    fn accepts_isolated_param(&mut self, id: u32, manual: bool) -> bool {
        if let Some(backend) = &self.isolated
            && (!self.iso_events.accepts_param(id, manual) || !backend.accepts_param(id, manual))
        {
            self.dropped_mirror_events = self.dropped_mirror_events.saturating_add(1);
            return false;
        }
        true
    }

    /// Events discarded by this node before entering the isolation ring.
    #[must_use]
    pub const fn dropped_mirror_events(&self) -> u64 {
        self.dropped_mirror_events
    }

    /// The child exited, hung, or the plug-in failed to start or process.
    /// The node is passing audio through (effects) or silent
    /// (instruments) instead of processing.
    #[must_use]
    pub fn processing_failed(&self) -> bool {
        #[cfg(plugin_bridge)]
        if let AudioInstance::Remote(remote) = &self.processor {
            return self.start_failed || remote.failed();
        }
        self.start_failed
            || self.isolated.as_ref().is_some_and(|backend| {
                backend.crashed() || backend.process_failed() || backend.stalled()
            })
    }

    /// Room for an ordinary event (note-on, parameter, modulation, CC),
    /// keeping [`RELEASE_RESERVE`] slots free for releases.
    pub(super) fn has_room(&self) -> bool {
        (self.input_events.len() as usize) + RELEASE_RESERVE < CLAP_EVENT_CAPACITY
    }

    /// Room for a parameter value or modulation event (lowest priority).
    fn has_param_room(&self) -> bool {
        (self.input_events.len() as usize) + PARAM_RESERVE < CLAP_EVENT_CAPACITY
    }

    /// Room for a release event, keeping two slots for a choke + pedal up.
    pub(super) fn has_release_room(&self) -> bool {
        (self.input_events.len() as usize) + 2 < CLAP_EVENT_CAPACITY
    }

    /// Sets the MIDI channel (clamped to 0..=15) for subsequent events. Any
    /// notes or pedals still sounding on the previous channel are released
    /// before the switch, so changing it mid-playback cannot stick them.
    pub fn set_midi_channel(&mut self, channel: u8) {
        let channel = channel.min(15);
        if channel != self.midi_channel {
            // `queue_all_notes_off` uses the current (old) channel for the
            // MIDI-dialect CCs and clears `held_seq_notes`.
            self.queue_all_notes_off();
            self.midi_channel = channel;
        }
    }

    pub fn set_bypassed(&mut self, bypassed: bool) {
        #[cfg(plugin_bridge)]
        if self.bypassed != bypassed && matches!(self.processor, AudioInstance::Remote(_)) {
            self.queue_all_notes_off();
        }
        self.bypassed = bypassed;
        // Lifecycle sync for an isolated child: drop every mirrored event
        // queued so far (they describe the pre-toggle world) and tell the
        // child about the toggle. Without this, events captured before
        // the switch would replay after unbypassing — including note-ons
        // whose note-offs were swallowed while bypassed, which would
        // stick forever.
        self.iso_events.clear();
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_BYPASS,
            0,
            u32::from(bypassed),
            0,
            0.0,
            None,
            None,
        );
    }

    /// Queues a real-time allocation-free parameter value change for the next `process_block`.
    pub fn queue_param_value(&mut self, param_id: u32, value: f64) {
        if self.push_param_event(param_id, value, true) {
            // A user edit: the UI re-saves the plug-in's state into the project.
            self.param_pending = true;
            #[cfg(plugin_bridge)]
            if let AudioInstance::Remote(remote) = &mut self.processor {
                remote.edit();
            }
        }
    }

    /// Like [`Self::queue_param_value`], for automation playback: the project's saved
    /// state is left alone, so playing automation doesn't mark the project edited.
    /// Returns whether the event was queued (callers must not treat a
    /// dropped value as sent).
    pub fn queue_automation_value(&mut self, param_id: u32, value: f64) -> bool {
        self.push_param_event(param_id, value, false)
    }

    fn push_param_event(&mut self, param_id: u32, value: f64, user_edit: bool) -> bool {
        if !self.has_param_room() {
            return false;
        }
        if !value.is_finite() {
            return false;
        }
        // Clamp to the activation-time spec range (sorted for binary
        // search); unknown ids are dropped instead of reaching native
        // plug-in code with unvalidated values.
        let value = match self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
        {
            Ok(index) => {
                let (_, min, max, _, stepped) = self.param_specs[index];
                let clamped = value.clamp(min, max);
                if stepped {
                    clamped.round().clamp(min, max)
                } else {
                    clamped
                }
            }
            Err(_) => return false,
        };
        if !self.accepts_isolated_param(param_id, user_edit) {
            return false;
        }
        let ev = ParamValueEvent::new(0, ClapId::new(param_id), Pckn::match_all(), value);
        self.input_events.push(&ev);
        let edit_sequence = match &self.isolated {
            Some(backend) if user_edit => backend.begin_edit(),
            _ => 0,
        };
        if edit_sequence != 0 {
            self.remember_manual_edit(param_id, value);
        }
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PARAM,
            0,
            param_id,
            edit_sequence,
            value,
            None,
            None,
        );
        true
    }

    /// Queues a non-destructive parameter modulation delta (PARAM_MOD) for
    /// the next `process_block` call. `amount` is in parameter-value units.
    pub fn queue_param_mod(&mut self, param_id: u32, amount: f64) -> bool {
        if !self.has_param_room() || !amount.is_finite() {
            return false;
        }
        // Unknown parameters are dropped (same validation as values).
        if self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
            .is_err()
        {
            return false;
        }
        if !self.accepts_isolated_param(param_id, false) {
            return false;
        }
        let ev = ParamModEvent::new(0, ClapId::new(param_id), Pckn::match_all(), amount);
        self.input_events.push(&ev);
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_PARAM_MOD,
            0,
            param_id,
            0,
            amount,
            None,
            None,
        );
        true
    }

    /// `(min, max)` range of a parameter on this node, if known.
    #[must_use]
    pub fn param_range(&self, param_id: u32) -> Option<(f64, f64)> {
        match self
            .param_specs
            .binary_search_by_key(&param_id, |(id, ..)| *id)
        {
            Ok(index) => Some((self.param_specs[index].1, self.param_specs[index].2)),
            Err(_) => None,
        }
    }
}
