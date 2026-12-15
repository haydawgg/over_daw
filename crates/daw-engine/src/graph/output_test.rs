//! Per-hardware-output-pair test tone: a short-ramped sine injected into one
//! stereo output pair after the mix, so multi-output routing (cue mixes,
//! `Out 15/16`, …) can be checked on a real interface without touching the
//! project. Live engine only: offline exports never receive the command.

/// Tone level: -18 dBFS, comfortably audible without being harsh.
const TONE_LEVEL: f32 = 0.125;
const TONE_HZ: f32 = 440.0;
/// Fade in/out time, long enough to be click-free.
const RAMP_SECS: f32 = 0.010;

/// Allocation-free test tone state (`Copy`, so the render loop can advance
/// a local copy while the mixer's direct buffers are borrowed).
#[derive(Debug, Clone, Copy)]
pub(super) struct OutputTestTone {
    /// Output pair index (`0` = Out 1/2).
    pub(super) pair: usize,
    phase: f32,
    phase_step: f32,
    envelope: f32,
    envelope_step: f32,
    /// Ramping out; the tone ends once the envelope reaches zero.
    stopping: bool,
}

impl OutputTestTone {
    pub(super) fn new(pair: usize, sample_rate: u32) -> Self {
        let rate = sample_rate.max(1) as f32;
        Self {
            pair,
            phase: 0.0,
            phase_step: TONE_HZ / rate,
            envelope: 0.0,
            envelope_step: 1.0 / (RAMP_SECS * rate).max(1.0),
            stopping: false,
        }
    }

    /// Starts the fade-out (idempotent).
    pub(super) fn stop(&mut self) {
        self.stopping = true;
    }

    /// Whether the tone has fully faded out and can be dropped.
    pub(super) fn finished(&self) -> bool {
        self.stopping && self.envelope <= 0.0
    }

    /// Next mono sample.
    pub(super) fn next_sample(&mut self) -> f32 {
        if self.stopping {
            self.envelope = (self.envelope - self.envelope_step).max(0.0);
        } else {
            self.envelope = (self.envelope + self.envelope_step).min(1.0);
        }
        let sample = (self.phase * std::f32::consts::TAU).sin() * TONE_LEVEL * self.envelope;
        self.phase += self.phase_step;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        sample
    }
}
