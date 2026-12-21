//! Processing an audio node: isolated, bypassed, plain and sidechained blocks.

use super::*;

impl ClapAudioNode {
    /// Isolated processing: forwards this block (already port-fed into
    /// `in_bufs`) through the child host and writes the result into
    /// `out_bufs`. Mirrored events ride along; the in-process processor
    /// never runs. Returns true when a backend exists (the client fills
    /// silence on a missed quantum, like a dead plug-in).
    fn process_isolated(
        &mut self,
        frames: usize,
        sidechain_connected: bool,
        transport: Option<&TransportEvent>,
    ) -> bool {
        let Some(out_main) = self.out_map.main else {
            self.iso_events.clear();
            return false;
        };
        // No audio input port (instruments): feed silence and still
        // forward the block — returning `false` here silenced every
        // isolated instrument. The dedicated silence buffer is never
        // written, so both channels can borrow it.
        let in_main = self.in_map.main;
        let in_right = self.in_map.right;
        let out_right = self.out_map.right;
        let sc_port = self.in_map.sidechain;
        self.resend_lost_manual_edits();
        let events = self.iso_events.as_slice();
        let param_output = {
            let (in_l, in_r): (&[f32], &[f32]) = match in_main {
                Some(main) => {
                    let left = &self.in_bufs[main][0][..frames];
                    let right = match in_right {
                        // Stereo split across two mono ports.
                        Some(port) => &self.in_bufs[port][0][..frames],
                        // One stereo port: channel 1 is the right side
                        // (feeding L into both would collapse the image).
                        // A mono port falls back to channel 0 for both.
                        None if self.in_bufs[main].len() > 1 => &self.in_bufs[main][1][..frames],
                        None => left,
                    };
                    (left, right)
                }
                None => {
                    let silence = &self.iso_silence[..frames];
                    (silence, silence)
                }
            };
            let sidechain = if sidechain_connected {
                sc_port.map(|port| {
                    let chans = &self.in_bufs[port];
                    let left: &[f32] = &chans[0][..frames];
                    let right: &[f32] = if chans.len() > 1 {
                        &chans[1][..frames]
                    } else {
                        left
                    };
                    (left, right)
                })
            } else {
                None
            };
            let backend = self.isolated.as_mut().expect("isolated backend");
            if backend.crashed() {
                // Reuse the normal failure reporting, dry effect fallback,
                // silent instrument fallback and latency removal.
                self.start_failed = true;
                self.iso_events.clear();
                return false;
            }
            backend.process_sc(
                in_l,
                in_r,
                sidechain,
                &mut self.iso_scratch_l[..frames],
                &mut self.iso_scratch_r[..frames],
                events,
                transport,
            );
            let param_output = backend.take_param_output();
            self.out_bufs[out_main][0][..frames].copy_from_slice(&self.iso_scratch_l[..frames]);
            match out_right.filter(|&port| port != out_main) {
                // Stereo split across two mono ports.
                Some(port) => {
                    self.out_bufs[port][0][..frames].copy_from_slice(&self.iso_scratch_r[..frames]);
                }
                // One stereo port: channel 1 takes the right side. (The
                // old code wrote it into channel 0, overwriting the left
                // and leaving the right silent.) A mono port keeps only
                // the left result; the caller duplicates it to both sides.
                None => {
                    if self.out_bufs[out_main].len() > 1 {
                        self.out_bufs[out_main][1][..frames]
                            .copy_from_slice(&self.iso_scratch_r[..frames]);
                    }
                }
            }
            param_output
        };
        self.plugin_param_output |= param_output;
        self.iso_events.clear();
        true
    }

    pub(super) fn flush_bypassed(&mut self) {
        let processor = match &mut self.processor {
            AudioInstance::Local(p) => p,
            #[cfg(plugin_bridge)]
            AudioInstance::Remote(_) => return,
            AudioInstance::Child(_) => {
                self.acknowledge_params();
                self.input_events.clear();
                return;
            }
        };
        let requested = processor.access_shared_handler(OverDawSharedHandler::take_flush_requested);
        if let Some(params) = self.params
            && (requested || !self.input_events.is_empty())
        {
            let mut detector = ParamOutputDetector::default();
            params.flush_active(
                &mut processor.plugin_handle(),
                &self.input_events.as_input(),
                &mut OutputEvents::from_buffer(&mut detector),
            );
            self.plugin_param_output |= detector.changed;
        }
        self.acknowledge_params();
        self.input_events.clear();
    }

    /// Resets the underlying CLAP audio processor state and clears pending events.
    pub fn reset(&mut self) {
        self.input_events.clear();
        self.held_seq_notes.fill(None);
        self.sequencer_channels = 0;
        match &mut self.processor {
            AudioInstance::Local(p) => p.reset(),
            #[cfg(plugin_bridge)]
            AudioInstance::Remote(remote) => remote.reset(),
            AudioInstance::Child(_) => {}
        }
        // Same lifecycle sync as bypass toggling: pending mirrored events
        // belong to the pre-reset world, and the child must reset too or
        // its held notes/stale events survive ours.
        self.iso_events.clear();
        self.mirror_isolation_event(
            crate::plugin_isolation::EVENT_RESET,
            0,
            0,
            0,
            0.0,
            None,
            None,
        );
    }

    /// Processes `frames` stereo samples through the CLAP plugin without allocating.
    ///
    /// For instruments, `in_l`/`in_r` may be empty slices. For effects, when bypassed,
    /// `in_l`/`in_r` are copied cleanly to `out_l`/`out_r`.
    pub fn process_block(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        self.process_block_sc(in_l, in_r, None, out_l, out_r, frames, transport);
    }

    /// Whether the plugin declared a second (sidechain) input port.
    #[must_use]
    pub fn has_sidechain(&self) -> bool {
        self.in_map.sidechain.is_some()
    }

    /// Like [`Self::process_block`], additionally feeding `sidechain` into
    /// the plugin's second input port when it has one (silence otherwise).
    #[allow(clippy::too_many_arguments)]
    pub fn process_block_sc(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        let remaining = self.meter.remaining.load(Ordering::Relaxed);
        let start = (remaining != 0).then(std::time::Instant::now);
        let count = frames
            .min(out_l.len())
            .min(out_r.len())
            .min(self.max_frames) as u64;
        self.run_block(in_l, in_r, sidechain, out_l, out_r, frames, transport);
        if let Some(start) = start
            && count != 0
        {
            self.meter
                .nanos
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            self.meter.frames.fetch_add(count, Ordering::Release);
            self.meter
                .latency
                .store(self.latency() as u64, Ordering::Relaxed);
            let _ = self.meter.remaining.compare_exchange(
                remaining,
                remaining.saturating_sub(count),
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_block(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
    ) {
        let frames = frames
            .min(out_l.len())
            .min(out_r.len())
            .min(self.max_frames);
        if frames == 0 {
            self.input_events.clear();
            return;
        }

        #[cfg(plugin_bridge)]
        if let AudioInstance::Remote(remote) = &mut self.processor {
            self.input_events.sort();
            let ok = remote.process(
                &self.input_events,
                transport,
                in_l,
                in_r,
                sidechain,
                &mut out_l[..frames],
                &mut out_r[..frames],
                self.bypassed,
            );
            self.input_events.clear();
            self.param_pending = false;
            if ok && !self.bypassed {
                return;
            }
            self.start_failed |= !ok;
            self.passthrough(in_l, in_r, out_l, out_r, frames);
            return;
        }
        if self.bypassed {
            if let Some(backend) = &mut self.isolated {
                // Forward edits while bypassed, without running the shadow
                // processor or playing the child's delayed output.
                let silence = &self.iso_silence[..frames];
                backend.process_sc(
                    silence,
                    silence,
                    None,
                    &mut self.iso_scratch_l[..frames],
                    &mut self.iso_scratch_r[..frames],
                    self.iso_events.as_slice(),
                    transport,
                );
                self.iso_events.clear();
                self.acknowledge_params();
                self.input_events.clear();
            } else {
                self.flush_bypassed();
            }
            self.passthrough(in_l, in_r, out_l, out_r, frames);
            self.steady_time = self.steady_time.saturating_add(frames as u64);
            return;
        }

        // Ports outside the map (aux inputs) hear silence, never stale audio.
        for channel in self.in_bufs.iter_mut().flatten() {
            channel[..frames].fill(0.0);
        }
        let in_map = self.in_map;
        if let Some(main) = in_map.main {
            if let Some(right) = in_map.right {
                // Stereo split across two mono ports.
                feed_port(&mut self.in_bufs[main], in_l, in_l, frames);
                feed_port(&mut self.in_bufs[right], in_r, in_r, frames);
            } else {
                feed_port(&mut self.in_bufs[main], in_l, in_r, frames);
            }
        }
        if let Some(port) = in_map.sidechain
            && let Some((sc_l, sc_r)) = sidechain
        {
            feed_port(&mut self.in_bufs[port], sc_l, sc_r, frames);
        }
        for channel in self.out_bufs.iter_mut().flatten() {
            channel[..frames].fill(0.0);
        }
        self.input_events.sort();

        let mut param_output = ParamOutputDetector::default();
        let status_ok = if self.isolated.is_some() {
            self.process_isolated(frames, sidechain.is_some(), transport)
        } else {
            let input_events = self.input_events.as_input();
            // Neither instrument nor insert slots route plugin-generated events downstream;
            // parameter output only marks the plug-in's state dirty for the host.
            let mut output_events = OutputEvents::from_buffer(&mut param_output);

            let input_audio = self
                .input_ports
                .with_input_buffers(self.in_bufs.iter_mut().map(|port| {
                    AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_input_only(
                            port.iter_mut()
                                .map(|b| InputChannel::variable(&mut b[..frames])),
                        ),
                    }
                }));
            // clack-host 0.2.0 sets the *port* bit for a constant channel.
            // A disconnected stereo aux on port 1 would only mark the right
            // channel. Correct its descriptor without touching the samples
            // or mistaking a connected but momentarily silent key for no key.
            let mut descriptors;
            let input_audio = if let Some(port) = in_map.sidechain.filter(|_| sidechain.is_none()) {
                let raw = input_audio.as_raw_buffers();
                descriptors = [raw[port]; MAX_AUDIO_PORTS];
                let ports = &mut descriptors[..raw.len()];
                ports.copy_from_slice(raw);
                ports[port].constant_mask = (1_u64 << ports[port].channel_count) - 1;
                // SAFETY: Only the constant mask changed. The original port
                // storage and all channels (each sliced to exactly `frames`)
                // stay alive and unmodified until process() returns below.
                unsafe { InputAudioBuffers::from_raw_buffers(ports, frames as u32) }
            } else {
                input_audio
            };
            let mut output_audio =
                self.output_ports
                    .with_output_buffers(self.out_bufs.iter_mut().map(|port| AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_output_only(
                            port.iter_mut().map(|b| &mut b[..frames]),
                        ),
                    }));
            // Latch both failure modes into `start_failed` (reported by
            // `processing_failed`): a refused `start_processing` *and* a
            // `process` that returns Err. Without the latter a plug-in
            // erroring mid-render silently passed audio through (or
            // silence) and offline export happily wrote the result.
            let mut started = None;
            if !self.start_failed {
                let processor = match &mut self.processor {
                    AudioInstance::Local(p) => p,
                    #[cfg(plugin_bridge)]
                    AudioInstance::Remote(_) => unreachable!(),
                    // Child-only nodes always have an isolated backend.
                    AudioInstance::Child(_) => unreachable!(),
                };
                match processor.ensure_processing_started() {
                    Ok(processor) => started = Some(processor),
                    Err(_) => self.start_failed = true,
                }
            }
            let processed = match started {
                Some(processor) => Some(processor.process(
                    &input_audio,
                    &mut output_audio,
                    &input_events,
                    &mut output_events,
                    Some(self.steady_time),
                    transport,
                )),
                None => None,
            };
            match processed {
                Some(Ok(_)) => true,
                Some(Err(_)) => {
                    self.start_failed = true;
                    false
                }
                None => false,
            }
        };

        self.plugin_param_output |= param_output.changed;
        self.acknowledge_params();
        self.input_events.clear();
        self.steady_time = self.steady_time.saturating_add(frames as u64);

        if status_ok && let Some(main_port) = self.out_map.main {
            let main = &self.out_bufs[main_port];
            if let Some(right_port) = self.out_map.right {
                let right = &self.out_bufs[right_port];
                for i in 0..frames {
                    out_l[i] = sanitize_sample(main[0][i]);
                    out_r[i] = sanitize_sample(right[0][i]);
                }
            } else if main.len() == 1 {
                for i in 0..frames {
                    let s = sanitize_sample(main[0][i]);
                    out_l[i] = s;
                    out_r[i] = s;
                }
            } else {
                for i in 0..frames {
                    out_l[i] = sanitize_sample(main[0][i]);
                    out_r[i] = sanitize_sample(main[1][i]);
                }
            }
        } else {
            self.passthrough(in_l, in_r, out_l, out_r, frames);
        }
    }

    fn passthrough(
        &self,
        in_l: &[f32],
        in_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
    ) {
        if self.role.is_effect() {
            let copy_n = frames.min(in_l.len()).min(in_r.len());
            out_l[..copy_n].copy_from_slice(&in_l[..copy_n]);
            out_r[..copy_n].copy_from_slice(&in_r[..copy_n]);
            out_l[copy_n..frames].fill(0.0);
            out_r[copy_n..frames].fill(0.0);
        } else {
            out_l[..frames].fill(0.0);
            out_r[..frames].fill(0.0);
        }
    }

    /// Stops audio processing. Call on the audio thread before retiring the node.
    pub fn stop_processing(&mut self) {
        match &mut self.processor {
            AudioInstance::Local(p) => {
                let _ = p.stop_processing();
            }
            #[cfg(plugin_bridge)]
            AudioInstance::Remote(_) => (),
            AudioInstance::Child(_) => (),
        }
    }

    /// Converts back to a [`StoppedPluginAudioProcessor`] so the main thread can pass it to
    /// [`PluginInstance::deactivate`]. The audio thread normally stopped it already; a node
    /// that never reached it (engine torn down first) is stopped here as a fallback.
    #[must_use]
    pub fn into_stopped(self) -> Option<StoppedPluginAudioProcessor<OverDawClapHost>> {
        match self.processor {
            AudioInstance::Local(PluginAudioProcessor::Started(started)) => {
                Some(started.stop_processing())
            }
            AudioInstance::Local(PluginAudioProcessor::Stopped(stopped)) => Some(stopped),
            #[cfg(plugin_bridge)]
            AudioInstance::Remote(_) => None,
            AudioInstance::Child(_) => None,
        }
    }
}
