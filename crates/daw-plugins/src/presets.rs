//! Factory presets for the built-in plug-ins: curated parameter override
//! lists, applied through [`crate::preset_state`] as ordinary state blobs.

use crate::host_api::delay;

/// One factory preset: parameter overrides by ID (values are clamped to
/// each parameter's range when the state blob is built).
pub struct FactoryPreset {
    pub plugin_id: &'static str,
    pub name: &'static str,
    pub params: &'static [(u32, f64)],
}

const DRUMS: &str = "org.overdaw.drums";
const KEYS: &str = "org.overdaw.fm-keys";
const CHORUS: &str = "org.overdaw.chorus";
const COMP: &str = "org.overdaw.compressor";
const EQ_ID: &str = "org.overdaw.eq";
const LIMITER: &str = "org.overdaw.limiter";
const REVERB: &str = "org.overdaw.reverb";
const DELAY: &str = "org.overdaw.delay";
const SAMPLER: &str = "org.overdaw.sampler";
const SATURATOR: &str = "org.overdaw.saturator";

/// Every factory preset, grouped by plug-in in display order.
pub const FACTORY_PRESETS: &[FactoryPreset] = &[
    // Drums: Kick Tune 0, Kick Decay 1, Snare Snap 2, Snare Decay 3,
    // Open Hat Decay 4, Tom Tune 5, Drive 6, Level 7.
    FactoryPreset {
        plugin_id: DRUMS,
        name: "Studio Kit",
        params: &[
            (0, 50.0),
            (1, 0.5),
            (2, 0.6),
            (3, 0.22),
            (4, 0.45),
            (5, 1.0),
            (6, 0.05),
            (7, 0.0),
        ],
    },
    FactoryPreset {
        plugin_id: DRUMS,
        name: "Punchy 808",
        params: &[(0, 42.0), (1, 0.9), (3, 0.15), (6, 0.35), (7, 2.0)],
    },
    FactoryPreset {
        plugin_id: DRUMS,
        name: "Crisp House",
        params: &[
            (0, 55.0),
            (1, 0.35),
            (2, 0.8),
            (3, 0.18),
            (4, 0.3),
            (6, 0.1),
        ],
    },
    FactoryPreset {
        plugin_id: DRUMS,
        name: "Lo-Fi Crunchy",
        params: &[
            (0, 48.0),
            (1, 0.6),
            (2, 0.3),
            (3, 0.35),
            (4, 0.7),
            (6, 0.65),
            (7, -3.0),
        ],
    },
    // FmKeys: Ratio 0, Brightness 1, Tine Decay 2, Attack 3, Decay 4,
    // Sustain 5, Release 6, Velocity 7, Detune 8, Level 9.
    FactoryPreset {
        plugin_id: KEYS,
        name: "Classic EP",
        params: &[(0, 1.0), (1, 0.45), (2, 0.7), (4, 1.8), (5, 0.3)],
    },
    FactoryPreset {
        plugin_id: KEYS,
        name: "Glass Bell",
        params: &[(0, 3.0), (1, 0.8), (2, 1.8), (4, 3.5), (5, 0.1), (6, 900.0)],
    },
    FactoryPreset {
        plugin_id: KEYS,
        name: "Warm Tine",
        params: &[(0, 2.0), (1, 0.25), (2, 0.5), (4, 1.2), (5, 0.45)],
    },
    FactoryPreset {
        plugin_id: KEYS,
        name: "Sub Bass",
        params: &[(0, 1.0), (1, 0.15), (2, 0.4), (4, 0.9), (5, 0.7), (9, 2.0)],
    },
    // Chorus: Rate 0, Depth 1, Delay 2, Width 3, Feedback 4, Mix 5.
    FactoryPreset {
        plugin_id: CHORUS,
        name: "Slow Ensemble",
        params: &[(0, 0.25), (1, 3.5), (2, 14.0), (5, 0.6)],
    },
    FactoryPreset {
        plugin_id: CHORUS,
        name: "Shimmer",
        params: &[(0, 1.8), (1, 5.0), (2, 9.0), (4, 0.35), (5, 0.5)],
    },
    FactoryPreset {
        plugin_id: CHORUS,
        name: "Dreamy Pad",
        params: &[(0, 0.45), (1, 2.0), (2, 16.0), (3, 0.8), (5, 0.7)],
    },
    // Compressor: Threshold 0, Ratio 1, Attack 2, Release 3, Knee 4, Makeup 5, Mix 6.
    FactoryPreset {
        plugin_id: COMP,
        name: "Vocal Smooth",
        params: &[
            (0, -20.0),
            (1, 3.0),
            (2, 15.0),
            (3, 150.0),
            (4, 8.0),
            (5, 2.0),
        ],
    },
    FactoryPreset {
        plugin_id: COMP,
        name: "Drum Bus Glue",
        params: &[
            (0, -14.0),
            (1, 2.0),
            (2, 30.0),
            (3, 200.0),
            (4, 10.0),
            (5, 1.0),
        ],
    },
    FactoryPreset {
        plugin_id: COMP,
        name: "Parallel Smash",
        params: &[
            (0, -30.0),
            (1, 10.0),
            (2, 3.0),
            (3, 100.0),
            (4, 2.0),
            (5, 6.0),
            (6, 0.6),
        ],
    },
    // EQ: HPF On 0, HPF Freq 1, Low Freq 2, Low Gain 3, Low-Mid Freq 4,
    // Low-Mid Gain 5, Low-Mid Q 6, High-Mid Freq 7, High-Mid Gain 8,
    // High-Mid Q 9, High Freq 10, High Gain 11, LPF On 12, LPF Freq 13, Output 14.
    FactoryPreset {
        plugin_id: EQ_ID,
        name: "Vocal Presence",
        params: &[(0, 1.0), (1, 90.0), (5, -2.0), (8, 3.0), (9, 1.2)],
    },
    FactoryPreset {
        plugin_id: EQ_ID,
        name: "Bass Clean",
        params: &[(0, 1.0), (1, 35.0), (3, -3.0), (2, 80.0)],
    },
    FactoryPreset {
        plugin_id: EQ_ID,
        name: "Master Air",
        params: &[(10, 12000.0), (11, 2.5), (12, 1.0), (13, 18000.0)],
    },
    // Limiter: Input Drive 0, Ceiling 1, Release 2, Soft Clip 3.
    FactoryPreset {
        plugin_id: LIMITER,
        name: "Master Glue",
        params: &[(0, 2.0), (1, -0.5), (2, 120.0)],
    },
    FactoryPreset {
        plugin_id: LIMITER,
        name: "Loud and Proud",
        params: &[(0, 8.0), (1, -0.3), (2, 60.0), (3, 1.0)],
    },
    FactoryPreset {
        plugin_id: LIMITER,
        name: "Transparent Ceiling",
        params: &[(0, 0.0), (1, -1.0), (2, 200.0)],
    },
    // Reverb: Size 0, Damping 1, Pre-delay 2, Width 3, Mix 4.
    FactoryPreset {
        plugin_id: REVERB,
        name: "Tight Room",
        params: &[(0, 0.25), (1, 0.6), (2, 4.0), (4, 0.25)],
    },
    FactoryPreset {
        plugin_id: REVERB,
        name: "Lush Hall",
        params: &[(0, 0.85), (1, 0.35), (2, 22.0), (4, 0.4)],
    },
    FactoryPreset {
        plugin_id: REVERB,
        name: "Ambient Plate",
        params: &[(0, 0.65), (1, 0.2), (2, 35.0), (3, 0.9), (4, 0.55)],
    },
    // Delay: independent free-time and tempo-sync settings.
    FactoryPreset {
        plugin_id: DELAY,
        name: "Slapback",
        params: &[(0, 110.0), (1, 0.15), (4, 0.3)],
    },
    FactoryPreset {
        plugin_id: DELAY,
        name: "Dotted Eighth",
        params: &[
            (delay::SYNC, delay::DOTTED_EIGHTH as f64),
            (delay::FEEDBACK, 0.45),
            (delay::TONE, 4500.0),
            (delay::MIX, 0.35),
        ],
    },
    FactoryPreset {
        plugin_id: DELAY,
        name: "Ducked Lead",
        params: &[
            (delay::SYNC, delay::DOTTED_EIGHTH as f64),
            (delay::FEEDBACK, 0.52),
            (delay::PING_PONG, 0.8),
            (delay::TONE, 4800.0),
            (delay::MIX, 0.4),
            (delay::DUCK, 0.8),
        ],
    },
    FactoryPreset {
        plugin_id: DELAY,
        name: "Dub Echo",
        params: &[(0, 380.0), (1, 0.75), (2, 0.8), (3, 2500.0), (4, 0.5)],
    },
    // Sampler: Root Key 0, Tune 1, Start 2, End 3, Loop 4, One-Shot 5,
    // Attack 6, Decay 7, Sustain 8, Release 9, Cutoff 10, Res 11, Level 12.
    FactoryPreset {
        plugin_id: SAMPLER,
        name: "Loop Pad",
        params: &[(4, 1.0), (6, 0.3), (7, 0.5), (8, 0.9), (9, 0.6)],
    },
    FactoryPreset {
        plugin_id: SAMPLER,
        name: "Drum One-Shot",
        params: &[(5, 1.0), (6, 0.0), (9, 0.15), (10, 12000.0)],
    },
    FactoryPreset {
        plugin_id: SAMPLER,
        name: "Dark Pluck",
        params: &[(6, 0.01), (8, 0.0), (9, 0.4), (10, 1800.0), (11, 0.4)],
    },
    // Saturator: Drive 0, Mix 1, Tone 2, Output 3.
    FactoryPreset {
        plugin_id: SATURATOR,
        name: "Warm Tape",
        params: &[(0, 8.0), (1, 0.85), (2, 0.75), (3, -3.0)],
    },
    FactoryPreset {
        plugin_id: SATURATOR,
        name: "Gentle Glue",
        params: &[(0, 3.0), (1, 0.5), (2, 0.9)],
    },
    FactoryPreset {
        plugin_id: SATURATOR,
        name: "Heavy Filth",
        params: &[(0, 24.0), (2, 0.35), (3, -6.0)],
    },
];

/// Factory presets available for one plug-in, in display order.
#[must_use]
pub fn factory_presets_for(plugin_id: &str) -> Vec<&'static FactoryPreset> {
    FACTORY_PRESETS
        .iter()
        .filter(|preset| preset.plugin_id == plugin_id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::Kernel;
    use crate::{
        Chorus, Compressor, Delay, Drums, Eq, FmKeys, Limiter, Reverb, Sampler, Saturator,
    };

    #[test]
    fn factory_presets_match_real_plugins_and_in_range_params() {
        let infos = [
            Drums::INFO,
            FmKeys::INFO,
            Chorus::INFO,
            Compressor::INFO,
            Reverb::INFO,
            Delay::INFO,
            Eq::INFO,
            Limiter::INFO,
            Sampler::INFO,
            Saturator::INFO,
        ];
        for preset in FACTORY_PRESETS {
            let info = infos
                .iter()
                .find(|info| info.id == preset.plugin_id)
                .unwrap_or_else(|| {
                    panic!(
                        "preset {} targets unknown plug-in {}",
                        preset.name, preset.plugin_id
                    )
                });
            assert!(!preset.params.is_empty(), "{} has no params", preset.name);
            for (id, value) in preset.params {
                let spec = info
                    .params
                    .iter()
                    .find(|spec| spec.id == *id)
                    .unwrap_or_else(|| panic!("{}: no param {id} on {}", preset.name, info.name));
                assert!(
                    *value >= spec.min && *value <= spec.max,
                    "{} param {} value {value} outside {}..={}",
                    preset.name,
                    spec.name,
                    spec.min,
                    spec.max
                );
            }
        }
        // Every built-in has at least three presets.
        for info in &infos {
            assert!(
                factory_presets_for(info.id).len() >= 3,
                "{} needs at least 3 factory presets",
                info.name
            );
        }
    }
}
