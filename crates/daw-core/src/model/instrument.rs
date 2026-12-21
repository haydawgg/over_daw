//! Built-in synth, filter and legacy master-effect parameters.

use super::*;

/// Oscillator waveform shapes supported by the built-in synth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Waveform {
    Sine,
    #[default]
    Saw,
    Square,
}

impl Waveform {
    /// Human-readable label for UI controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Saw => "Saw",
            Self::Square => "Square",
        }
    }
}

/// ADSR amplitude envelope parameters in seconds / normalized sustain.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AdsrParams {
    pub attack_secs: f32,
    pub decay_secs: f32,
    pub sustain_level: f32,
    pub release_secs: f32,
}

impl Default for AdsrParams {
    fn default() -> Self {
        Self {
            attack_secs: 0.008,
            decay_secs: 0.16,
            sustain_level: 0.65,
            release_secs: 0.18,
        }
    }
}

impl AdsrParams {
    /// Clamps envelope parameters to click-free, finite ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let clamp_time = |v: f32, min: f32| {
            if v.is_finite() {
                v.clamp(min, 5.0)
            } else {
                min
            }
        };
        let sustain = if self.sustain_level.is_finite() {
            self.sustain_level.clamp(0.0, 1.0)
        } else {
            0.65
        };
        Self {
            attack_secs: clamp_time(self.attack_secs, 0.002),
            decay_secs: clamp_time(self.decay_secs, 0.002),
            sustain_level: sustain,
            release_secs: clamp_time(self.release_secs, 0.005),
        }
    }
}

/// One MPE zone. Member count zero keeps ordinary MIDI pitch bend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MpeZone {
    pub upper: bool,
    pub members: u8,
    pub bend_semitones: u8,
}
impl Default for MpeZone {
    fn default() -> Self {
        Self {
            upper: false,
            members: 0,
            bend_semitones: 48,
        }
    }
}
impl MpeZone {
    pub fn manager(self) -> u8 {
        if self.upper { 15 } else { 0 }
    }
    pub fn member(self, channel: u8) -> bool {
        channel < 16
            && channel != self.manager()
            && channel.abs_diff(self.manager()) <= self.members.min(15)
    }
}

/// Synth instrument patch configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SynthPatch {
    #[serde(default)]
    pub mpe: MpeZone,
    pub waveform: Waveform,
    pub adsr: AdsrParams,
    pub gain: f32,
}

impl Default for SynthPatch {
    fn default() -> Self {
        Self {
            mpe: Default::default(),
            waveform: Waveform::Saw,
            adsr: AdsrParams::default(),
            gain: 0.25,
        }
    }
}

/// Per-track 12 dB/oct low-pass and high-pass filter settings. The two are
/// switched separately; `enabled`, `cutoff_hz` and `resonance` are the low-pass.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FilterParams {
    pub enabled: bool,
    pub cutoff_hz: f32,
    pub resonance: f32,
    /// Removes rumble and low mud below `high_pass_hz`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub high_pass: bool,
    #[serde(
        default = "default_high_pass_hz",
        skip_serializing_if = "is_default_high_pass_hz"
    )]
    pub high_pass_hz: f32,
}

const fn default_high_pass_hz() -> f32 {
    FilterParams::DEFAULT.high_pass_hz
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_default_high_pass_hz(hz: &f32) -> bool {
    *hz == FilterParams::DEFAULT.high_pass_hz
}

impl Default for FilterParams {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl FilterParams {
    /// Both filters off.
    pub const DEFAULT: Self = Self {
        enabled: false,
        cutoff_hz: 8_000.0,
        resonance: 0.15,
        high_pass: false,
        high_pass_hz: 80.0,
    };

    /// Clamps cutoff and resonance to stable finite audio ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let cutoff_hz = if self.cutoff_hz.is_finite() {
            self.cutoff_hz.clamp(20.0, 20_000.0)
        } else {
            8_000.0
        };
        let resonance = if self.resonance.is_finite() {
            self.resonance.clamp(0.0, 0.95)
        } else {
            0.15
        };
        Self {
            enabled: self.enabled,
            cutoff_hz,
            resonance,
            high_pass: self.high_pass,
            high_pass_hz: if self.high_pass_hz.is_finite() {
                self.high_pass_hz.clamp(20.0, 1_000.0)
            } else {
                Self::DEFAULT.high_pass_hz
            },
        }
    }
}

/// Master bus algorithmic reverb settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MasterReverbParams {
    pub enabled: bool,
    /// Room size, `0.0` (small) to `1.0` (hall).
    pub size: f32,
    /// High-frequency damping of the tail, `0.0` (bright) to `1.0` (dark).
    pub damping: f32,
    /// Wet level added on top of the dry signal, `0.0..=1.0`.
    pub mix: f32,
}

impl Default for MasterReverbParams {
    fn default() -> Self {
        Self {
            enabled: false,
            size: 0.6,
            damping: 0.45,
            mix: 0.2,
        }
    }
}

impl MasterReverbParams {
    /// Clamps every field to a stable finite range.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let unit = |value: f32, fallback: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            enabled: self.enabled,
            size: unit(self.size, defaults.size),
            damping: unit(self.damping, defaults.damping),
            mix: unit(self.mix, defaults.mix),
        }
    }
}

/// Master bus stereo delay effect settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MasterDelayParams {
    pub enabled: bool,
    pub time_ms: f32,
    pub feedback: f32,
    pub mix: f32,
}

impl Default for MasterDelayParams {
    fn default() -> Self {
        Self {
            enabled: false,
            time_ms: 375.0,
            feedback: 0.35,
            mix: 0.25,
        }
    }
}

impl MasterDelayParams {
    /// Clamps delay time, feedback, and wet mix to stable finite ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let time_ms = if self.time_ms.is_finite() {
            self.time_ms.clamp(10.0, 1_500.0)
        } else {
            375.0
        };
        let feedback = if self.feedback.is_finite() {
            self.feedback.clamp(0.0, 0.9)
        } else {
            0.35
        };
        let mix = if self.mix.is_finite() {
            self.mix.clamp(0.0, 1.0)
        } else {
            0.25
        };
        Self {
            enabled: self.enabled,
            time_ms,
            feedback,
            mix,
        }
    }
}
