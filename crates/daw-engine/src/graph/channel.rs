//! Per-track channel strip: gain, pan and smoothing state for one mixer slot.

use super::*;

impl TrackChannel {
    /// The channel's delay lines, indexed like [`DELAY_LINE_MAX`].
    pub(super) fn delay_line_mut(&mut self, line: u8) -> Option<&mut CompensationDelay> {
        let line = usize::from(line);
        match line {
            0 => Some(&mut self.dry_compensation),
            1 => Some(&mut self.track_compensation),
            2 => Some(&mut self.return_alignment),
            n if n < 3 + MAX_RETURNS => self.send_delays.get_mut(n - 3),
            n if n < 3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS => {
                self.sc_delays.get_mut(n - (3 + MAX_RETURNS))
            }
            n if n < 3 + MAX_RETURNS + 2 * daw_core::MAX_TRACK_EFFECTS => self
                .sc_main_delays
                .get_mut(n - (3 + MAX_RETURNS + daw_core::MAX_TRACK_EFFECTS)),
            _ => None,
        }
    }

    /// Frames reserved by the compensation lines (live engines start at 0).
    #[cfg(test)]
    pub(super) fn delay_capacity(&self) -> usize {
        self.dry_compensation.capacity()
            + self.track_compensation.capacity()
            + self.return_alignment.capacity()
            + self
                .send_delays
                .iter()
                .map(CompensationDelay::capacity)
                .sum::<usize>()
    }

    /// Clears every compensation line (no stale audio may replay).
    pub(super) fn reset_delays(&mut self) {
        self.dry_compensation.reset();
        self.track_compensation.reset();
        self.return_alignment.reset();
        for line in &mut self.send_delays {
            line.reset();
        }
        for line in &mut self.sc_delays {
            line.reset();
        }
        for line in &mut self.sc_main_delays {
            line.reset();
        }
        self.sc_tap_frames = 0;
        self.sc_sources = [0; daw_core::MAX_TRACK_EFFECTS];
    }

    pub(super) fn new(sample_rate: u32, growable: bool) -> Self {
        Self {
            in_use: false,
            track_id: 0,
            sample_rate: sample_rate.max(1),
            synth: Synth::new(sample_rate),
            filter: StereoSvfFilter::new(sample_rate),
            // Every compensation line starts empty. Live engines request
            // growth from the host; offline engines grow inline on first use,
            // so 128 idle tracks do not reserve the worst-case delay memory.
            dry_compensation: CompensationDelay::growable(),
            track_compensation: CompensationDelay::growable(),
            return_alignment: CompensationDelay::growable(),
            send_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            sc_sources: [0; daw_core::MAX_TRACK_EFFECTS],
            sc_main_delays: std::array::from_fn(|_| CompensationDelay::growable()),
            inline_growth: !growable,
            volume: 0.8,
            pan: 0.0,
            util_trim_target: 1.0,
            util_trim_current: 1.0,
            util_phase_target: 1.0,
            util_phase_current: 1.0,
            util_width_target: 1.0,
            util_width_current: 1.0,
            modulators: [None; MAX_MODULATORS],
            mod_runtime: [ModRuntime::default(); MAX_MODULATORS],
            note_fx: TrackNoteFxChain::new(sample_rate),
            auto_volume: None,
            is_vca: false,
            vca: 0,
            vca_gain: 1.0,
            vca_muted: false,
            auto_pan: None,
            auto_sends: [None; MAX_RETURNS],
            muted: false,
            solo: false,
            frozen: false,
            current_gain_l: 0.0,
            current_gain_r: 0.0,
            current_gate: 1.0,
            block_peak_l: 0.0,
            block_peak_r: 0.0,
            chunk_peak_l: 0.0,
            chunk_peak_r: 0.0,
            last_chunk_peak: 0.0,
            dry_muted: false,
            is_return: false,
            is_group: false,
            output_bus: 0,
            hardware_output: None,
            midi_in_port_mask: 0xFF,
            midi_in_channel: None,
            midi_armed: false,
            monitor_map: None,
            midi_out_port: None,
            hardware_sequence_suppressed: false,
            midi_out_channel: 0,
            hardware_live: HardwareMidiState::default(),
            hardware_sequenced: HardwareSequenced::default(),
            hardware_note_ids: vec![[0; 128]; 16].into_boxed_slice(),
            sends: [(0, 0.0, false); MAX_RETURNS],
            send_current: [0.0; MAX_RETURNS],
            out_l: vec![0.0; MAX_BLOCK_FRAMES],
            out_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_history: Default::default(),
            sc_tap_l: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_r: vec![0.0; MAX_BLOCK_FRAMES],
            sc_tap_frames: 0,
            master_sc_l: vec![0.0; MAX_BLOCK_FRAMES],
            master_sc_r: vec![0.0; MAX_BLOCK_FRAMES],
        }
    }

    pub(super) fn activate(&mut self, params: TrackParams, any_solo: bool, immediate: bool) {
        self.in_use = true;
        self.track_id = params.track_id;
        self.synth.hard_reset();
        self.reset_delays();
        // Offline engines preallocate the always-needed dry/output lines when
        // the project is loaded (`immediate`), so rendering stays
        // allocation-free. Idle slots stay empty, channels added later in an
        // offline session grow only if their path actually needs delay, and
        // the stem-only alignment line is added by set_stem_taps.
        if self.inline_growth && immediate {
            self.dry_compensation = CompensationDelay::new(DELAY_LINE_MAX[0]);
            self.track_compensation = CompensationDelay::new(DELAY_LINE_MAX[1]);
        }
        if immediate {
            self.synth.apply_patch_immediate(params.patch);
            self.filter.set_params_immediate(params.filter);
        } else {
            self.synth.apply_patch(params.patch);
            self.filter.reset();
            self.filter.set_params(params.filter);
        }
        self.volume = sanitize_volume(params.volume);
        self.pan = sanitize_pan(params.pan);
        self.auto_volume = None;
        self.is_vca = false;
        self.vca = 0;
        self.vca_gain = 1.0;
        self.vca_muted = false;
        self.auto_pan = None;
        self.auto_sends = [None; MAX_RETURNS];
        self.muted = params.muted;
        self.solo = params.solo;
        self.frozen = params.frozen;
        let (gl, gr) = self.target_gains(any_solo, self.solo);
        self.current_gain_l = gl;
        self.current_gain_r = gr;
        self.current_gate = self.target_gate(any_solo, self.solo);
        self.block_peak_l = 0.0;
        self.block_peak_r = 0.0;
        self.chunk_peak_l = 0.0;
        self.chunk_peak_r = 0.0;
        self.last_chunk_peak = 0.0;
        self.dry_muted = false;
        // A reused slot must not inherit the previous track's modulators,
        // note-FX holds, or utility state.
        self.modulators = [None; MAX_MODULATORS];
        self.mod_runtime = [ModRuntime::default(); MAX_MODULATORS];
        self.note_fx = TrackNoteFxChain::new(self.sample_rate);
        self.util_trim_target = 1.0;
        self.util_trim_current = 1.0;
        self.util_phase_target = 1.0;
        self.util_phase_current = 1.0;
        self.util_width_target = 1.0;
        self.util_width_current = 1.0;
        self.is_return = false;
        self.is_group = false;
        self.output_bus = 0;
        self.hardware_output = None;
        self.midi_in_port_mask = 0xFF;
        self.midi_in_channel = None;
        self.midi_armed = false;
        self.monitor_map = None;
        self.midi_out_port = None;
        self.hardware_sequence_suppressed = false;
        self.midi_out_channel = 0;
        self.hardware_live = HardwareMidiState::default();
        self.hardware_sequenced = HardwareSequenced::default();
        self.sends = [(0, 0.0, false); MAX_RETURNS];
        self.send_current = [0.0; MAX_RETURNS];
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        for history in &mut self.sc_history {
            history.fill(0.0);
        }
        self.sc_tap_l.fill(0.0);
        self.sc_tap_r.fill(0.0);
        self.master_sc_l.fill(0.0);
        self.master_sc_r.fill(0.0);
    }

    /// Mute/solo gate for pre-fader taps: returns are solo-safe, and
    /// anything `solo_audible` (full routing walk) stays in.
    pub(super) fn target_gate(&self, any_solo: bool, solo_audible: bool) -> f32 {
        if !self.muted && !self.vca_muted && (self.is_return || !any_solo || solo_audible) {
            1.0
        } else {
            0.0
        }
    }

    pub(super) fn target_gains(&self, _any_solo: bool, _solo_audible: bool) -> (f32, f32) {
        // Mute/solo is applied once by `current_gate` (see the render loop);
        // folding it in here as well squared the gate and made reused slots
        // fade in at the wrong level.
        if self.is_vca {
            // A VCA only scales its members; it never reaches a bus.
            return (0.0, 0.0);
        }
        if self.frozen {
            // The frozen render already holds the fader and VCA gain.
            return (1.0, 1.0);
        }
        let vca = self.vca_gain;
        if self.is_group || self.is_return {
            // Stereo buses pass audio through: unity at center pan and
            // never above 1.0 per channel. Constant-power law here cost
            // every group bus 3 dB at pan 0.
            let pan = self.auto_pan.unwrap_or(self.pan).clamp(-1.0, 1.0);
            let g = self.auto_volume.unwrap_or(self.volume) * vca;
            return (
                g * (1.0 - pan).clamp(0.0, 1.0),
                g * (1.0 + pan).clamp(0.0, 1.0),
            );
        }
        let pan_norm = (self.auto_pan.unwrap_or(self.pan) + 1.0) * 0.5;
        let angle = pan_norm * FRAC_PI_2;
        let mut pan_l = angle.cos();
        let mut pan_r = angle.sin();
        if pan_l < 1e-6 {
            pan_l = 0.0;
        }
        if pan_r < 1e-6 {
            pan_r = 0.0;
        }
        let g = self.auto_volume.unwrap_or(self.volume) * vca;
        (g * pan_l, g * pan_r)
    }
}
