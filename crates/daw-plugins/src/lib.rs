//! OverDAW's built-in CLAP plugins.
//!
//! The DAW loads these in-process through [`OverDawEntry`] (no `.clap` file needed). The
//! `overdaw-clap` crate exports the same entry as a standalone bundle for other hosts.

use std::ffi::CStr;

use clack_plugin::entry::prelude::*;
use clack_plugin::host::HostInfo;
use clack_plugin::plugin::{PluginDescriptor, PluginInstance};

mod chorus;
mod compressor;
mod delay;
mod drum_rack;
mod drums;
pub mod dsp;
mod dynamics;
pub use dynamics::{DynamicEq, TransientShaper};
pub const DYNAMIC_EQ_ID: &str = "org.overdaw.dynamic-eq";
pub const LOOKAHEAD_EQ_ID: &str = "org.overdaw.dynamic-eq-ahead";
pub const TRANSIENT_ID: &str = "org.overdaw.transient-shaper";
mod eq;
mod framework;
pub mod gm_player;
pub mod host_api;
mod keys;
mod limiter;
pub mod presets;
mod reverb;
pub mod sampler;
mod saturator;
#[cfg(feature = "test-plugins")]
pub mod test_plugins;

pub use chorus::Chorus;
pub use compressor::{Compressor, gain_reduction};
pub use delay::Delay;
pub use drum_rack::{
    DRUM_RACK_MAGIC, DRUM_RACK_VERSION, DrumPadMeta, DrumRack, MAX_PAD_FRAMES,
    MAX_RACK_TOTAL_FRAMES, PAD_COUNT, RACK_BASE_KEY, RackVariations, clear_pad_in_state,
    decode_pad_peaks, parse_pad_metas, update_pad_in_state,
};
pub use drums::Drums;
pub use eq::Eq;
pub use framework::{
    BuiltinPlugin, Kernel, MAX_PARAMS, METER_PARAM_ID, ParamSpec, PluginInfo, Unit,
};
pub use gm_player::{
    GM_PLAYER_ID, GM_PROGRAM_NAMES, GmPlayer, find_available_soundfont, gm_soundfont_path,
    gm_state_params, pack_gm_state, parse_soundfont_path,
};
pub use keys::FmKeys;
pub use limiter::Limiter;
pub use reverb::Reverb;
pub use sampler::Sampler;
pub use saturator::Saturator;

pub const VENDOR: &str = "OverDAW";
pub const URL: &str = "https://github.com/overdaw";

/// Built-in reverb's plug-in id (the default effect on new reverb returns).
pub const REVERB_ID: &str = "org.overdaw.reverb";
/// Built-in delay's plug-in id.
pub const DELAY_ID: &str = "org.overdaw.delay";
/// Built-in EQ's plug-in id.
pub const EQ_ID: &str = "org.overdaw.eq";
/// Built-in compressor's plug-in id.
pub const COMPRESSOR_ID: &str = "org.overdaw.compressor";
/// Built-in limiter's plug-in id.
pub const LIMITER_ID: &str = "org.overdaw.limiter";
/// Built-in drums' plug-in id.
pub const DRUMS_ID: &str = "org.overdaw.drums";
/// Built-in sampler's plug-in id.
pub const SAMPLER_ID: &str = "org.overdaw.sampler";
/// Built-in 16-pad multi-sample drum rack's plug-in id.
pub const DRUM_RACK_ID: &str = "org.overdaw.drum-rack";
/// Built-in saturator's plug-in id.
pub const SATURATOR_ID: &str = "org.overdaw.saturator";

/// Saved-state bytes for a built-in plug-in with some parameters changed from their
/// defaults, e.g. a 100 %-wet reverb for a return track. `None` for unknown plug-ins.
#[must_use]
pub fn preset_state(plugin_id: &str, overrides: &[(u32, f64)]) -> Option<Vec<u8>> {
    let params = [
        Drums::INFO,
        FmKeys::INFO,
        Chorus::INFO,
        Compressor::INFO,
        DynamicEq::<false>::INFO,
        DynamicEq::<true>::INFO,
        TransientShaper::INFO,
        Reverb::INFO,
        Delay::INFO,
        Eq::INFO,
        Limiter::INFO,
        Sampler::INFO,
        DrumRack::INFO,
        Saturator::INFO,
        GmPlayer::INFO,
    ]
    .into_iter()
    .find(|info| info.id == plugin_id)?
    .params;
    let mut state = framework::STATE_MAGIC.to_vec();
    state.extend((params.len() as u32).to_le_bytes());
    for spec in params {
        let value = overrides
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map_or(spec.default, |&(_, value)| value);
        state.extend(spec.id.to_le_bytes());
        state.extend(value.clamp(spec.min, spec.max).to_le_bytes());
    }
    if plugin_id == SAMPLER_ID || plugin_id == DRUM_RACK_ID {
        // Explicit empty extra payload: applying a factory preset must
        // clear any previously loaded samples (Undo back to a preset with
        // no samples otherwise keeps the stale `extra`).
        state.extend(b"ODX1");
        state.extend(0_u32.to_le_bytes());
    }
    Some(state)
}

/// Merges a preset state into an existing one, preserving the existing
/// `ODX1` extra payload (loaded sample PCM / references / slice table)
/// when the preset carries an empty or missing extra. Factory presets
/// are parameter-only by design (`preset_state`), so applying one must
/// not silently wipe a user's loaded sample; fresh inserts still start
/// empty because they have no existing extra to preserve.
#[must_use]
pub fn merge_preset_state(existing: &[u8], preset: &[u8]) -> Vec<u8> {
    fn split(blob: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
        if blob.len() < 8 || &blob[..4] != framework::STATE_MAGIC.as_slice() {
            return None;
        }
        let count = u32::from_le_bytes(blob[4..8].try_into().ok()?) as usize;
        let params_end = 8usize.checked_add(count.checked_mul(12)?)?;
        let params = blob.get(..params_end)?;
        let rest = blob.get(params_end..)?;
        if rest.len() < 8 || &rest[..4] != b"ODX1" {
            return Some((params, None));
        }
        let len = u32::from_le_bytes(rest[4..8].try_into().ok()?) as usize;
        Some((params, rest.get(..8usize.checked_add(len)?)))
    }
    let Some((preset_params, preset_extra)) = split(preset) else {
        return preset.to_vec();
    };
    let preset_has_extra = preset_extra.is_some_and(|extra| extra.len() > 8);
    if preset_has_extra {
        return preset.to_vec();
    }
    let Some((_, Some(existing_extra))) = split(existing) else {
        return preset.to_vec();
    };
    if existing_extra.len() <= 8 {
        return preset.to_vec();
    }
    let mut merged = Vec::with_capacity(preset_params.len() + existing_extra.len());
    merged.extend_from_slice(preset_params);
    merged.extend_from_slice(existing_extra);
    merged
}

/// A built-in reverb or delay set to 100 % wet, as a return-track effect should be.
#[must_use]
pub fn fully_wet_state(plugin_id: &str) -> Option<Vec<u8>> {
    let mix = match plugin_id {
        REVERB_ID => reverb::MIX_ID,
        DELAY_ID => delay::MIX_ID,
        _ => return None,
    };
    preset_state(plugin_id, &[(mix, 1.0)])
}

type Instantiate = for<'a> fn(HostInfo<'a>, &'a PluginDescriptor) -> PluginInstance<'a>;

/// Every built-in plugin: its descriptor and how to create an instance.
pub struct OverDawFactory {
    plugins: Vec<(PluginDescriptor, Instantiate)>,
}

impl OverDawFactory {
    fn entry<K: Kernel>() -> (PluginDescriptor, Instantiate) {
        (K::INFO.descriptor(), BuiltinPlugin::<K>::instantiate)
    }

    pub fn new() -> Self {
        let plugins = vec![
            Self::entry::<Drums>(),
            Self::entry::<FmKeys>(),
            Self::entry::<Chorus>(),
            Self::entry::<Compressor>(),
            Self::entry::<Reverb>(),
            Self::entry::<Delay>(),
            Self::entry::<Eq>(),
            Self::entry::<Limiter>(),
            Self::entry::<Sampler>(),
            Self::entry::<DrumRack>(),
            Self::entry::<Saturator>(),
            Self::entry::<GmPlayer>(),
            Self::entry::<DynamicEq<false>>(),
            Self::entry::<DynamicEq<true>>(),
            Self::entry::<TransientShaper>(),
        ];
        #[cfg(feature = "test-plugins")]
        let plugins = {
            let mut plugins = plugins;
            plugins.push(Self::entry::<test_plugins::CrashPlugin>());
            plugins.push(Self::entry::<test_plugins::HangPlugin>());
            plugins.push(Self::entry::<test_plugins::SlowPlugin>());
            plugins
        };
        Self { plugins }
    }
}

impl Default for OverDawFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactoryImpl for OverDawFactory {
    fn plugin_count(&self) -> u32 {
        self.plugins.len() as u32
    }

    fn plugin_descriptor(&self, index: u32) -> Option<&PluginDescriptor> {
        self.plugins
            .get(index as usize)
            .map(|(descriptor, _)| descriptor)
    }

    fn create_plugin<'a>(
        &'a self,
        host_info: HostInfo<'a>,
        plugin_id: &CStr,
    ) -> Option<PluginInstance<'a>> {
        self.plugins
            .iter()
            .find(|(descriptor, _)| descriptor.id() == Some(plugin_id))
            .map(|(descriptor, instantiate)| instantiate(host_info, descriptor))
    }
}

/// CLAP entry exposing all built-in plugins.
pub struct OverDawEntry {
    factory: PluginFactoryWrapper<OverDawFactory>,
}

impl Entry for OverDawEntry {
    fn new(_bundle_path: Option<&CStr>) -> Result<Self, EntryLoadError> {
        Ok(Self {
            factory: PluginFactoryWrapper::new(OverDawFactory::new()),
        })
    }

    fn declare_factories<'a>(&'a self, builder: &mut EntryFactories<'a>) {
        builder.register_factory(&self.factory);
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::{AllocDisabler, assert_no_alloc};

    use super::*;

    #[global_allocator]
    static A: AllocDisabler = AllocDisabler;

    const SR: f32 = 48_000.0;

    fn defaults<K: Kernel>() -> Vec<f32> {
        K::INFO
            .params
            .iter()
            .map(|spec| spec.default as f32)
            .collect()
    }

    fn peak(buffer: &[f32]) -> f32 {
        buffer
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    }

    #[cfg(feature = "test-plugins")]
    #[test]
    fn isolation_test_plugins_are_exported() {
        let factory = OverDawFactory::new();
        let ids: Vec<_> = factory
            .plugins
            .iter()
            .map(|(d, _)| d.id().unwrap().to_str().unwrap().to_owned())
            .collect();
        for id in ["org.overdaw.test.crash", "org.overdaw.test.hang"] {
            assert!(ids.iter().any(|candidate| candidate == id), "{id}");
        }
    }

    #[test]
    fn plugin_ids_are_unique_and_params_fit() {
        let factory = OverDawFactory::new();
        let mut ids: Vec<_> = factory
            .plugins
            .iter()
            .map(|(d, _)| d.id().unwrap().to_owned())
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), factory.plugins.len());
        for info in [
            &Drums::INFO,
            &FmKeys::INFO,
            &Chorus::INFO,
            &Compressor::INFO,
            &DynamicEq::<false>::INFO,
            &DynamicEq::<true>::INFO,
            &TransientShaper::INFO,
            &Reverb::INFO,
            &Delay::INFO,
            &Eq::INFO,
            &Limiter::INFO,
            &Sampler::INFO,
            &Saturator::INFO,
        ] {
            assert!(
                info.params.len() <= MAX_PARAMS,
                "{} has too many params",
                info.name
            );
            let mut param_ids: Vec<_> = info.params.iter().map(|spec| spec.id).collect();
            param_ids.dedup();
            assert_eq!(param_ids.len(), info.params.len());
            for spec in info.params {
                assert!(
                    spec.min <= spec.default && spec.default <= spec.max,
                    "{}: {}",
                    info.name,
                    spec.name
                );
            }
        }
    }

    #[test]
    fn every_drum_on_the_gm_map_sounds_and_decays_without_allocating() {
        let params = defaults::<Drums>();
        let mut drums = Drums::new(SR, 512);
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        for key in [
            35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 56, 57, 59,
        ] {
            drums.reset();
            let mut loudest = 0.0_f32;
            let mut last = 0.0;
            assert_no_alloc(|| {
                drums.note_on(key, 1.0);
                for block in 0..(4 * 48_000 / 512) {
                    drums.render(&params, &mut left, &mut right);
                    let level = peak(&left).max(peak(&right));
                    assert!(
                        level.is_finite() && level <= 1.0,
                        "key {key} clipped: {level}"
                    );
                    if block < 20 {
                        loudest = loudest.max(level);
                    }
                    last = level;
                }
            });
            assert!(loudest > 0.05, "key {key} is silent ({loudest})");
            assert!(last < 1e-3, "key {key} never decays ({last})");
        }
    }

    #[test]
    fn closed_hat_chokes_the_open_hat() {
        let params = defaults::<Drums>();
        let mut drums = Drums::new(SR, 4800);
        let (mut left, mut right) = (vec![0.0; 4800], vec![0.0; 4800]);
        drums.note_on(46, 1.0);
        drums.render(&params, &mut left, &mut right);
        drums.note_on(42, 1.0);
        for _ in 0..3 {
            drums.render(&params, &mut left, &mut right);
        }
        assert!(
            peak(&left) < 1e-3,
            "open hat kept ringing after the closed hat"
        );
    }

    #[test]
    fn fm_keys_play_polyphonically_and_release() {
        let params = defaults::<FmKeys>();
        let mut keys = FmKeys::new(SR, 1024);
        let (mut left, mut right) = (vec![0.0; 1024], vec![0.0; 1024]);
        assert_no_alloc(|| {
            for key in [60, 64, 67, 72, 76, 79, 84, 88, 91] {
                keys.note_on(key, 0.8);
            }
            keys.pitch_bend(1.0);
            keys.render(&params, &mut left, &mut right);
        });
        let held = peak(&left);
        assert!(held > 0.05 && held <= 1.0, "chord level {held}");
        for key in 0..128 {
            keys.note_off(key);
        }
        for _ in 0..(3 * 48_000 / 1024) {
            keys.render(&params, &mut left, &mut right);
        }
        assert!(peak(&left) < 1e-4, "voices never released");
    }

    #[test]
    fn chorus_dry_mix_passes_audio_and_wet_mix_modulates_it() {
        let mut params = defaults::<Chorus>();
        let mut chorus = Chorus::new(SR, 256);
        let input: Vec<f32> = (0..256).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        params[5] = 0.0;
        let (mut left, mut right) = (input.clone(), input.clone());
        for _ in 0..8 {
            left.copy_from_slice(&input);
            right.copy_from_slice(&input);
            chorus.render(&params, &mut left, &mut right);
        }
        assert!(left.iter().zip(&input).all(|(a, b)| (a - b).abs() < 1e-3));

        params[5] = 1.0;
        let mut chorus = Chorus::new(SR, 256);
        for _ in 0..40 {
            left.copy_from_slice(&input);
            right.copy_from_slice(&input);
            assert_no_alloc(|| chorus.render(&params, &mut left, &mut right));
        }
        assert!(
            left.iter().zip(&right).any(|(a, b)| (a - b).abs() > 1e-3),
            "width should decorrelate channels"
        );
    }

    fn impulse_tail<K: Kernel>(params: &[f32]) -> (f32, f32) {
        let mut kernel = K::new(SR, 512);
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        let mut early = 0.0_f32;
        let mut late = 0.0_f32;
        assert_no_alloc(|| {
            for block in 0..200 {
                left.fill(0.0);
                right.fill(0.0);
                if block == 0 {
                    left[0] = 1.0;
                    right[0] = 1.0;
                }
                kernel.render(params, &mut left, &mut right);
                let level = peak(&left).max(peak(&right));
                assert!(level.is_finite() && level < 4.0);
                if (10..40).contains(&block) {
                    early = early.max(level);
                }
                if block > 190 {
                    late = late.max(level);
                }
            }
        });
        (early, late)
    }

    #[test]
    fn reverb_and_delay_ring_after_an_impulse_and_then_die_away() {
        let mut reverb = defaults::<Reverb>();
        reverb[4] = 1.0;
        let (early, late) = impulse_tail::<Reverb>(&reverb);
        assert!(early > 1e-3, "reverb tail {early}");
        assert!(late < early * 0.1, "reverb decays ({late} vs {early})");

        let mut delay = defaults::<Delay>();
        delay[0] = 100.0;
        delay[4] = 1.0;
        let (early, late) = impulse_tail::<Delay>(&delay);
        assert!(early > 0.05, "echoes {early}");
        assert!(late < early, "echoes fade ({late} vs {early})");
    }

    #[test]
    fn preset_state_overrides_only_the_named_params() {
        let state = fully_wet_state(REVERB_ID).unwrap();
        assert_eq!(&state[..4], b"ODP1");
        let count = u32::from_le_bytes(state[4..8].try_into().unwrap()) as usize;
        assert_eq!(count, Reverb::INFO.params.len());
        let values: Vec<(u32, f64)> = state[8..]
            .chunks(12)
            .map(|c| {
                (
                    u32::from_le_bytes(c[..4].try_into().unwrap()),
                    f64::from_le_bytes(c[4..].try_into().unwrap()),
                )
            })
            .collect();
        assert!(values.contains(&(reverb::MIX_ID, 1.0)));
        assert!(
            values.contains(&(0, 0.7)),
            "other params keep their defaults"
        );
        assert!(fully_wet_state("org.overdaw.drums").is_none());
    }

    #[test]
    fn merge_preset_state_preserves_loaded_sample_extra() {
        fn with_extra(mut state: Vec<u8>, payload: &[u8]) -> Vec<u8> {
            state.truncate(state.len() - 8); // drop empty ODX1 header
            state.extend_from_slice(b"ODX1");
            state.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            state.extend_from_slice(payload);
            state
        }
        // Existing state: preset params + a non-empty ODX1 payload.
        let existing = with_extra(preset_state(SAMPLER_ID, &[]).unwrap(), b"ODPCM_FACTORY");
        let merged = merge_preset_state(&existing, &preset_state(SAMPLER_ID, &[(0, 0.5)]).unwrap());
        assert!(merged.ends_with(b"ODPCM_FACTORY"), "sample payload kept");
        // A preset with its own extra wins outright.
        let preset_with_extra = with_extra(preset_state(SAMPLER_ID, &[]).unwrap(), b"ODPRESET");
        let merged = merge_preset_state(&existing, &preset_with_extra);
        assert!(merged.ends_with(b"ODPRESET"));
        // No existing extra: preset passes through unchanged.
        let merged = merge_preset_state(
            &preset_state(SAMPLER_ID, &[]).unwrap(),
            &preset_state(SAMPLER_ID, &[]).unwrap(),
        );
        assert!(merged.ends_with(b"ODX1\0\0\0\0"));
    }

    #[test]
    fn sampler_preset_carries_empty_sample_payload() {
        let state = preset_state(SAMPLER_ID, &[]).unwrap();
        assert!(
            state.ends_with(b"ODX1\0\0\0\0"),
            "empty ODX1 clears loaded sample"
        );
    }

    #[test]
    fn compressor_reduces_loud_signals_and_leaves_quiet_ones() {
        let params = defaults::<Compressor>();
        let mut comp = Compressor::new(SR, 4800);
        let (mut left, mut right) = (vec![0.9; 4800], vec![0.9; 4800]);
        for _ in 0..5 {
            left.fill(0.9);
            right.fill(0.9);
            comp.render(&params, &mut left, &mut right);
        }
        assert!(
            comp.reduction_db() > 8.0,
            "reduction {}",
            comp.reduction_db()
        );
        assert!(left[4799] < 0.4);

        let mut comp = Compressor::new(SR, 4800);
        left.fill(0.01);
        right.fill(0.01);
        comp.render(&params, &mut left, &mut right);
        assert!((left[4799] - 0.01).abs() < 1e-4);
    }

    fn sine_amplitude(freq: f32, seconds: f32) -> Vec<f32> {
        let frames = (SR * seconds) as usize;
        (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / SR).sin() * 0.5)
            .collect()
    }

    fn rms_tail(samples: &[f32]) -> f32 {
        let tail = &samples[samples.len() / 2..];
        (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt()
    }

    #[test]
    fn eq_flat_is_transparent_and_bands_shape_the_spectrum() {
        let params = defaults::<Eq>();
        let input = sine_amplitude(1000.0, 0.25);
        let mut eq = Eq::new(SR, 512);
        let (mut left, mut right) = (input.clone(), input.clone());
        assert_no_alloc(|| {
            eq.render(&params, &mut left[..], &mut right[..]);
        });
        for (a, b) in left.iter().zip(&input) {
            assert!((a - b).abs() < 1e-5, "flat EQ must be transparent");
        }

        // HPF on at 200 Hz: 50 Hz down >15 dB, 2 kHz passes within ~0.5 dB.
        let mut hpf = defaults::<Eq>();
        hpf[0] = 1.0;
        hpf[1] = 200.0;
        for (freq, expect_db) in [(50.0_f32, -15.0_f32), (2000.0, 0.0)] {
            let signal = sine_amplitude(freq, 1.0);
            let in_rms = rms_tail(&signal);
            let mut eq = Eq::new(SR, 4096);
            let (mut l, mut r) = (signal.clone(), signal.clone());
            eq.render(&hpf, &mut l, &mut r);
            let out_db = 20.0 * (rms_tail(&l) / in_rms).log10();
            if expect_db < 0.0 {
                assert!(out_db < expect_db, "{freq} Hz through HPF: {out_db} dB");
            } else {
                assert!(out_db.abs() < 0.5, "{freq} Hz through HPF: {out_db} dB");
            }
        }

        // Peaking +12 dB at 1 kHz boosts 1 kHz by ~12 dB, leaves 100 Hz alone.
        let mut peak = defaults::<Eq>();
        peak[7] = 1000.0;
        peak[8] = 12.0;
        peak[9] = 1.0;
        for (freq, expect_db) in [(1000.0_f32, 12.0_f32), (100.0, 0.0)] {
            let signal = sine_amplitude(freq, 1.0);
            let in_rms = rms_tail(&signal);
            let mut eq = Eq::new(SR, 4096);
            let (mut l, mut r) = (signal.clone(), signal.clone());
            eq.render(&peak, &mut l, &mut r);
            let out_db = 20.0 * (rms_tail(&l) / in_rms).log10();
            assert!(
                (out_db - expect_db).abs() < 1.5,
                "{freq} Hz peak: {out_db} dB (want ~{expect_db})"
            );
        }
    }

    #[test]
    fn publish_meter_reports_gain_reduction_without_allocating() {
        // Compressor on a loud signal reports positive reduction dB.
        let mut params = defaults::<Compressor>();
        params[0] = -24.0; // threshold low enough to engage
        let mut comp = Compressor::new(SR, 512);
        let mut left = sine_amplitude(440.0, 0.25);
        let mut right = left.clone();
        assert_no_alloc(|| comp.render(&params, &mut left, &mut right));
        let meter_db = f32::from_bits(comp.publish_meter());
        assert!(
            meter_db > 0.0,
            "compressor meter should report GR, got {meter_db}"
        );

        // Limiter driven into its ceiling likewise.
        let mut params = defaults::<Limiter>();
        params[0] = 12.0;
        let mut limiter = Limiter::new(SR, 512);
        let mut left = vec![0.9_f32; 4_800];
        let mut right = left.clone();
        assert_no_alloc(|| limiter.render(&params, &mut left, &mut right));
        let meter_db = f32::from_bits(limiter.publish_meter());
        assert!(
            meter_db > 0.0,
            "limiter meter should report GR, got {meter_db}"
        );

        // Drums publish a voice bitmask: silent = 0, a kick hit sets bit 0 (after render).
        let mut params = defaults::<Drums>();
        let mut drums = Drums::new(SR, 512);
        assert_eq!(drums.publish_meter(), 0);
        drums.note_on(36, 1.0);
        let mut left = vec![0.0_f32; 256];
        let mut right = vec![0.0_f32; 256];
        assert_no_alloc(|| drums.render(&params, &mut left, &mut right));
        assert!(
            (f32::from_bits(drums.publish_meter()) as u32) & 1 != 0,
            "kick bit should be set after trigger, got {:#x}",
            drums.publish_meter()
        );
        let _ = &mut params;
    }

    #[test]
    fn limiter_never_overshoots_and_delays_by_the_lookahead() {
        assert_eq!(Limiter::latency_samples(SR), 240);
        let lookahead = Limiter::latency_samples(SR) as usize;

        // Sudden full-scale step with +12 dB drive and a -1 dB ceiling:
        // nothing out may exceed the ceiling.
        let mut params = defaults::<Limiter>();
        params[0] = 12.0;
        params[1] = -1.0;
        let ceiling = crate::dsp::db_to_gain(-1.0);
        let mut limiter = Limiter::new(SR, 512);
        let mut left = vec![0.0_f32; 48_000];
        let mut right = vec![0.0_f32; 48_000];
        for sample in &mut left[1000..] {
            *sample = 1.0;
        }
        right.copy_from_slice(&left);
        assert_no_alloc(|| limiter.render(&params, &mut left, &mut right));
        let peak_out = peak(&left).max(peak(&right));
        assert!(
            peak_out <= ceiling + 1e-4,
            "limiter overshot: {peak_out} > {ceiling}"
        );
        assert!(limiter.reduction_db() > 0.0);

        // No click (audit P1-1): with a continuous signal underneath, the
        // lookahead-averaged gain ramp bounds the sample-to-sample output
        // derivative while the reduction lands on the *pre-transient*
        // audio exiting the delay line. (The delayed step's own edge at
        // exit is the input discontinuity itself and is excluded.)
        let mut clicky = Limiter::new(SR, 512);
        let mut click_l: Vec<f32> = (0..48_000)
            .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SR).sin())
            .collect();
        for sample in &mut click_l[1000..] {
            *sample += 0.75;
        }
        let mut click_r = click_l.clone();
        assert_no_alloc(|| clicky.render(&params, &mut click_l, &mut click_r));
        let max_delta = click_l[1000..1240]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        // (An instant gain step would delta by ~0.78 × the exiting signal.)
        assert!(
            max_delta < 0.08,
            "gain reduction clicks on pre-transient audio: max delta {max_delta}"
        );

        // Below the ceiling the signal passes at unity, delayed exactly by
        // the lookahead.
        let params = defaults::<Limiter>();
        let mut limiter = Limiter::new(SR, 512);
        let input = sine_amplitude(440.0, 0.25);
        let (mut l, mut r) = (input.clone(), input.clone());
        assert_no_alloc(|| limiter.render(&params, &mut l, &mut r));
        for i in lookahead..input.len() {
            assert!(
                (l[i] - input[i - lookahead]).abs() < 1e-5,
                "unity-delayed sample {i} differs"
            );
        }
    }

    #[test]
    fn limiter_ceiling_drop_mid_stream_never_overshoots() {
        let mut params = defaults::<Limiter>();
        params[1] = 0.0; // 0 dB ceiling initially
        let mut limiter = Limiter::new(SR, 512);

        // Warm up the delay line and gain ring with a full-scale signal at 0 dB ceiling.
        let mut pre_l = vec![1.0_f32; 1024];
        let mut pre_r = vec![-1.0_f32; 1024];
        assert_no_alloc(|| limiter.render(&params, &mut pre_l, &mut pre_r));

        // Automate Ceiling abruptly down to -6 dB: no sample in the lookahead
        // transition window may exceed the new ceiling.
        params[1] = -6.0;
        let new_ceiling = crate::dsp::db_to_gain(-6.0);
        let mut post_l = vec![1.0_f32; 1024];
        let mut post_r = vec![-1.0_f32; 1024];
        assert_no_alloc(|| limiter.render(&params, &mut post_l, &mut post_r));
        let peak_out = peak(&post_l).max(peak(&post_r));
        assert!(
            peak_out <= new_ceiling + 1e-6,
            "limiter overshot new ceiling after step-down: {peak_out} > {new_ceiling}"
        );
    }
    #[test]
    fn default_delay_treats_left_and_right_alike() {
        let mut params = defaults::<Delay>();
        params[0] = 100.0;
        params[4] = 1.0;
        assert_eq!(params[2], 0.5, "the default ping-pong amount");
        let echoes = |left: f32, right: f32| {
            let mut delay = Delay::new(SR, 512);
            let (mut l, mut r) = (vec![0.0_f32; 48_000], vec![0.0_f32; 48_000]);
            delay.render(&params, &mut l, &mut r);
            let (mut l, mut r) = (vec![0.0_f32; 24_000], vec![0.0_f32; 24_000]);
            (l[0], r[0]) = (left, right);
            delay.render(&params, &mut l, &mut r);
            (l, r)
        };
        let (from_left, from_right) = (echoes(1., 0.), echoes(0., 1.));
        assert!(peak(&from_left.0) > 0.3);
        assert_eq!(from_left.0, from_right.1, "same side");
        assert_eq!(from_left.1, from_right.0, "other side");
        let both = echoes(1., 1.);
        assert_eq!(both.0, both.1, "a centered sound echoes in the center");
    }

    #[test]
    fn ping_pong_delay_bounces_mono_impulse_between_channels() {
        let mut params = defaults::<Delay>();
        params[0] = 100.0; // 100 ms = 4_800 samples at 48 kHz
        params[1] = 0.5;
        params[2] = 1.0;
        params[4] = 1.0;
        let mut delay = Delay::new(SR, 512);
        // Settle the time/mix smoothers before the impulse.
        let (mut silence_l, mut silence_r) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
        for _ in 0..96 {
            delay.render(&params, &mut silence_l, &mut silence_r);
        }
        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        for block in 0..48 {
            let (mut l, mut r) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
            if block == 0 {
                l[0] = 1.0;
                r[0] = 1.0;
            }
            delay.render(&params, &mut l, &mut r);
            out_l.extend_from_slice(&l);
            out_r.extend_from_slice(&r);
        }
        let peak = |data: &[f32], range: std::ops::Range<usize>| {
            data[range]
                .iter()
                .fold(0.0_f32, |peak, &s| peak.max(s.abs()))
        };
        let echo1_l = peak(&out_l, 4_000..7_500);
        let echo1_r = peak(&out_r, 4_000..7_500);
        let echo2_r = peak(&out_r, 8_500..12_500);
        let echo2_l = peak(&out_l, 8_500..12_500);
        let echo3_l = peak(&out_l, 13_500..18_000);
        let echo3_r = peak(&out_r, 13_500..18_000);
        assert!(echo1_l > 0.3, "echo 1 on L: {echo1_l}");
        assert!(
            echo1_r < echo1_l * 0.15,
            "echo 1 must not leak to R at full ping-pong: L {echo1_l} R {echo1_r}"
        );
        assert!(
            echo2_r > echo1_l * 0.04 && echo2_r < echo1_l * 0.9,
            "echo 2 bounces to R at feedback level: {echo2_r} vs {echo1_l}"
        );
        assert!(echo2_l < echo2_r * 0.3, "echo 2 stays off L");
        assert!(
            echo3_l > echo1_l * 0.01 && echo3_l < echo1_l * 0.6,
            "echo 3 bounces back to L: {echo3_l} vs {echo1_l}"
        );
        assert!(echo3_r < echo3_l * 0.3, "echo 3 stays off R");
    }

    #[test]
    fn reverb_dc_input_stays_bounded() {
        let mut params = defaults::<Reverb>();
        params[0] = 1.0; // Size
        params[4] = 1.0; // Mix (wet only)
        let mut reverb = Reverb::new(SR, 512);
        let mut last_l = vec![0.0_f32; 512];
        let mut last_r = vec![0.0_f32; 512];
        for _ in 0..288 {
            let (mut l, mut r) = (vec![0.5_f32; 512], vec![0.5_f32; 512]);
            reverb.render(&params, &mut l, &mut r);
            last_l = l;
            last_r = r;
        }
        let mean_abs = last_l
            .iter()
            .chain(&last_r)
            .map(|s| f64::from(s.abs()))
            .sum::<f64>()
            / (last_l.len() + last_r.len()) as f64;
        assert!(
            mean_abs < 0.1,
            "steady DC through reverb must stay bounded, mean abs {mean_abs}"
        );
    }

    #[test]
    fn delay_tail_tracks_feedback_and_mix() {
        let delay = Delay::new(SR, 512);
        let mut params = defaults::<Delay>();
        params[0] = 100.0;
        params[1] = 0.5;
        params[4] = 1.0;
        let half = delay.tail_frames(&params);
        assert!(half > 0, "delay tail {half}");
        params[1] = 0.8;
        let longer = delay.tail_frames(&params);
        assert!(
            longer > half,
            "more feedback rings longer ({longer} vs {half})"
        );
        assert!(f64::from(longer) <= 30.0 * f64::from(SR));
        params[4] = 0.0;
        assert_eq!(delay.tail_frames(&params), 0, "a dry delay has no tail");
    }

    #[test]
    fn reverb_tail_is_bounded_and_silent_when_dry() {
        let reverb = Reverb::new(SR, 512);
        let mut params = defaults::<Reverb>();
        params[0] = 0.8;
        params[4] = 1.0;
        let tail = reverb.tail_frames(&params);
        assert!(tail > 0, "reverb tail {tail}");
        assert!(
            f64::from(tail) <= 30.0 * f64::from(SR),
            "capped tail {tail}"
        );
        params[4] = 0.0;
        assert_eq!(reverb.tail_frames(&params), 0, "a dry reverb has no tail");
    }

    #[test]
    fn zero_tail_kernels_report_no_tail() {
        assert_eq!(Eq::new(SR, 512).tail_frames(&defaults::<Eq>()), 0);
        assert_eq!(
            Compressor::new(SR, 512).tail_frames(&defaults::<Compressor>()),
            0
        );
        assert_eq!(
            Saturator::new(SR, 512).tail_frames(&defaults::<Saturator>()),
            0
        );
    }
}
