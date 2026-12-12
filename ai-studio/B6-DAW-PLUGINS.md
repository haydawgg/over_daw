# OverDAW AI Studio context - daw-plugins: built-in instruments, effects and framework

Generated: 2026-12-11 21:56
Repository: https://github.com/haydawgg/over_daw.git
Commit: 1fd465d (main)
Working tree: modified tracked files (packs contain the working tree)

Contents (19 files):
- `crates/daw-plugins/Cargo.toml` (20 lines, 0.5 KB)
- `crates/daw-plugins/src/lib.rs` (854 lines, 29.9 KB)
- `crates/daw-plugins/src/framework.rs` (1267 lines, 47.2 KB)
- `crates/daw-plugins/src/host_api.rs` (356 lines, 13.3 KB)
- `crates/daw-plugins/src/presets.rs` (315 lines, 9.4 KB)
- `crates/daw-plugins/src/dsp.rs` (347 lines, 9.3 KB)
- `crates/daw-plugins/src/drum_rack.rs` (1193 lines, 40.4 KB)
- `crates/daw-plugins/src/sampler.rs` (845 lines, 31.6 KB)
- `crates/daw-plugins/src/gm_player.rs` (661 lines, 21.1 KB)
- `crates/daw-plugins/src/keys.rs` (235 lines, 7.9 KB)
- `crates/daw-plugins/src/drums.rs` (439 lines, 16.0 KB)
- `crates/daw-plugins/src/chorus.rs` (113 lines, 4.1 KB)
- `crates/daw-plugins/src/compressor.rs` (183 lines, 6.6 KB)
- `crates/daw-plugins/src/delay.rs` (154 lines, 5.4 KB)
- `crates/daw-plugins/src/eq.rs` (381 lines, 13.2 KB)
- `crates/daw-plugins/src/limiter.rs` (208 lines, 7.3 KB)
- `crates/daw-plugins/src/reverb.rs` (228 lines, 7.9 KB)
- `crates/daw-plugins/src/saturator.rs` (303 lines, 10.9 KB)
- `crates/daw-plugins/src/test_plugins.rs` (102 lines, 2.7 KB)

Every file is verbatim. It starts after a `### FILE` heading and a four-backtick fence, and ends at the matching fence.

---

### FILE `crates/daw-plugins/Cargo.toml` (20 lines, 0.5 KB)

````toml
[package]
name = "daw-plugins"
description = "OverDAW's built-in CLAP instruments and effects"
version.workspace = true
edition.workspace = true
license.workspace = true

[features]
# Deliberately crashing / hanging / slow plug-ins used only by isolation
# tests. Never enabled by the DAW build.
test-plugins = []

[dependencies]
clack-plugin.workspace = true
rustysynth.workspace = true
clack-extensions = { workspace = true, features = ["clack-plugin"] }
directories.workspace = true

[dev-dependencies]
assert_no_alloc.workspace = true
````

### FILE `crates/daw-plugins/src/lib.rs` (854 lines, 29.9 KB)

````rust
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
    MAX_RACK_TOTAL_FRAMES, PAD_COUNT, RACK_BASE_KEY, clear_pad_in_state, decode_pad_peaks,
    parse_pad_metas, update_pad_in_state,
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
````

### FILE `crates/daw-plugins/src/framework.rs` (1267 lines, 47.2 KB)

````rust
//! Generic CLAP glue shared by every built-in plugin.
//!
//! A plugin only implements [`Kernel`]: its DSP, its note handling and a static parameter table.
//! [`BuiltinPlugin`] turns that into a full CLAP plugin with audio/note ports, automatable
//! parameters, saved state and sample-accurate event handling.

use std::ffi::CStr;
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::latency::{PluginLatency, PluginLatencyImpl};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, ParamRescanFlags,
    PluginAudioProcessorParams, PluginMainThreadParams, PluginParams,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_extensions::tail::{HostTail, PluginTail, PluginTailImpl, TailLength};
use clack_plugin::events::Match;
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::host::HostInfo;
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

/// Upper bound on parameters per plugin, so the audio thread can keep a fixed-size copy.
pub const MAX_PARAMS: usize = 24;
/// Reserved read-only meter parameter id (standard CLAP param, hidden):
/// carries the kernel's published meter value (gain reduction dB as f32 for
/// dynamics plug-ins, active-voice bitmask for drums).
pub const METER_PARAM_ID: u32 = 0xFFFF_0001;
/// Largest effect input sample a kernel ever sees (+24 dBFS).
pub const MAX_INPUT_SAMPLE: f32 = 16.0;
/// Pitch-bend range applied to MIDI pitch-wheel messages, in semitones.
pub const PITCH_BEND_RANGE: f32 = 2.0;

pub(crate) const STATE_MAGIC: &[u8; 4] = b"ODP1";
/// Trailing marker for the extra (non-parameter) state section.
const EXTRA_MAGIC: &[u8; 4] = b"ODX1";

/// How a parameter value is shown to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// 0..1 shown as 0..100 %.
    Percent,
    Decibels,
    Hertz,
    Milliseconds,
    Seconds,
    /// `n : 1` compression ratios.
    Ratio,
    /// Frequency multiples such as FM operator ratios.
    Multiplier,
    Cents,
    /// General MIDI program number (0..127) shown with its preset name.
    GmProgram,
    /// Plain number with two decimals.
    Plain,
}

/// Static description of one automatable parameter.
#[derive(Clone, Copy, Debug)]
pub struct ParamSpec {
    pub id: u32,
    pub name: &'static str,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub unit: Unit,
    pub stepped: bool,
}

impl ParamSpec {
    pub const fn new(
        id: u32,
        name: &'static str,
        min: f64,
        max: f64,
        default: f64,
        unit: Unit,
    ) -> Self {
        Self {
            id,
            name,
            min,
            max,
            default,
            unit,
            stepped: false,
        }
    }

    pub const fn stepped(mut self) -> Self {
        self.stepped = true;
        self
    }

    fn clamp(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.default;
        }
        let value = value.clamp(self.min, self.max);
        if self.stepped { value.round() } else { value }
    }

    fn format(&self, value: f64, out: &mut impl std::fmt::Write) -> std::fmt::Result {
        match self.unit {
            Unit::Percent => write!(out, "{:.0} %", value * 100.0),
            Unit::Decibels => write!(out, "{value:+.1} dB"),
            Unit::Hertz if value >= 1000.0 => write!(out, "{:.2} kHz", value / 1000.0),
            Unit::Hertz => write!(out, "{value:.2} Hz"),
            Unit::Milliseconds => write!(out, "{value:.1} ms"),
            Unit::Seconds => write!(out, "{value:.2} s"),
            Unit::Ratio => write!(out, "{value:.1} : 1"),
            Unit::Multiplier if self.stepped => write!(out, "x{value:.0}"),
            Unit::Multiplier => write!(out, "x{value:.2}"),
            Unit::Cents => write!(out, "{value:.1} ct"),
            Unit::GmProgram => {
                let idx = (value.round() as i64).clamp(0, 127) as usize;
                write!(out, "{idx}: {}", crate::gm_player::GM_PROGRAM_NAMES[idx])
            }
            Unit::Plain => write!(out, "{value:.2}"),
        }
    }

    fn parse(&self, text: &str) -> Option<f64> {
        let lower = text.trim().to_ascii_lowercase();
        let number: String = lower
            .trim_start_matches('x')
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
            .collect();
        let mut value: f64 = number.parse().ok()?;
        match self.unit {
            Unit::Percent => value /= 100.0,
            Unit::Hertz if lower.ends_with("khz") => value *= 1000.0,
            Unit::Milliseconds
                if lower.ends_with(" s") || (lower.ends_with('s') && !lower.ends_with("ms")) =>
            {
                value *= 1000.0
            }
            _ => {}
        }
        Some(self.clamp(value))
    }
}

/// Static metadata for a built-in plugin.
pub struct PluginInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub features: &'static [&'static CStr],
    pub instrument: bool,
    /// Declares a second, non-main stereo input port used as a sidechain detector feed.
    pub has_sidechain: bool,
    pub params: &'static [ParamSpec],
}

impl PluginInfo {
    pub fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor::new(self.id, self.name)
            .with_vendor(crate::VENDOR)
            .with_url(crate::URL)
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_description(self.description)
            .with_features(self.features.iter().copied())
    }

    fn spec(&self, id: u32) -> Option<(usize, &ParamSpec)> {
        self.params
            .iter()
            .enumerate()
            .find(|(_, spec)| spec.id == id)
    }
}

/// The DSP half of a built-in plugin. Everything here runs on the audio thread except `new`.
pub trait Kernel: Send + Sized + 'static {
    const INFO: PluginInfo;

    /// Allocates all buffers the kernel will ever need. Called during activation.
    fn new(sample_rate: f32, max_frames: usize) -> Self;
    fn reset(&mut self);
    fn note_on(&mut self, _key: u8, _velocity: f32) {}
    fn note_off(&mut self, _key: u8) {}
    /// Whether the kernel interprets sustain pedal (CC 64) itself, so the
    /// framework must pass it through instead of latching note-offs. Used by
    /// instruments whose engine (e.g. rustysynth) already tracks the pedal.
    fn handles_sustain(&self) -> bool {
        false
    }
    /// Raw MIDI controller change from the host (0..=127). Only delivered for
    /// CC 64 on kernels that opt into [`Self::handles_sustain`].
    fn control_change(&mut self, _cc: u8, _value: u8) {}
    /// Copies the current effective parameter values into kernel-local
    /// state. Called before the event loop and after every parameter
    /// event, so events handled at sample 0 (and freshly loaded presets)
    /// already see current values instead of activation defaults. Kernels
    /// that cache parameters for `note_on`-time use override this.
    fn sync_params(&mut self, _params: &[f32]) {}
    /// Silences every voice immediately.
    fn choke(&mut self) {
        self.reset();
    }
    fn pitch_bend(&mut self, _semitones: f32) {}
    /// Receives the extra (non-parameter) state section saved by the host
    /// during activation, if any (e.g. a sampler's PCM). Runs off the
    /// process callback, so allocation is fine here.
    fn load_extra(&mut self, _data: &[u8]) {}
    /// Receives the sidechain port's samples for this span before `render`
    /// (empty slices when the host provides no sidechain signal).
    fn set_sidechain(&mut self, _left: &[f32], _right: &[f32]) {}
    /// Whether the host has a sidechain source connected this block,
    /// signalled explicitly (host constant-mask), independent of level —
    /// a connected but silent source must still drive the detector.
    fn set_sidechain_connected(&mut self, _connected: bool) {}
    /// Processing latency in samples at `sample_rate` (reported to hosts for
    /// plugin delay compensation; the kernel's own delay must match it).
    fn latency_samples(_sample_rate: f32) -> u32 {
        0
    }
    /// Estimated tail length in frames at the kernel's active sample rate
    /// (captured in [`Kernel::new`]) for the parameter snapshot `params`,
    /// indexed like [`PluginInfo::params`]. `0` means no tail. Reported to
    /// hosts through the CLAP `tail` extension, so it must stay cheap,
    /// allocation-free and lock-free.
    fn tail_frames(&self, _params: &[f32]) -> u32 {
        0
    }
    /// Renders one span of audio. Effects receive their input already in `left`/`right`;
    /// instruments receive silence. `params` is indexed like [`PluginInfo::params`].
    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]);
    /// Live meter value published after each process block (one relaxed
    /// atomic store, zero allocation). Default: no meter.
    fn publish_meter(&self) -> u32 {
        0
    }
    /// Main thread: decides whether a changed extra section can be applied
    /// live, without re-activation. Return `true` after encoding the live
    /// part of `new` into `live` when `new` differs from `old` only in
    /// fields [`Self::apply_live`] can apply (e.g. drum pad mix settings,
    /// not PCM). Default: every extra change needs a restart.
    fn live_extra_delta(_old: &[u8], _new: &[u8], _live: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        false
    }
    /// Audio thread: applies a live snapshot produced by
    /// [`Self::live_extra_delta`]. Must not allocate.
    fn apply_live(&mut self, _live: &[u8; LIVE_EXTRA_BYTES]) {}
}

/// Size of the restart-free live extra snapshot (see [`Kernel::live_extra_delta`]).
pub const LIVE_EXTRA_BYTES: usize = 512;
const LIVE_WORDS: usize = LIVE_EXTRA_BYTES / 4;

/// Single-writer seqlock carrying a live extra snapshot from the main thread
/// to the audio thread without locks or allocation.
struct LiveExtra {
    seq: AtomicU32,
    words: [AtomicU32; LIVE_WORDS],
}

impl LiveExtra {
    fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            words: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    /// Main thread only (single writer).
    fn publish(&self, bytes: &[u8; LIVE_EXTRA_BYTES]) {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        for (word, chunk) in self.words.iter().zip(bytes.as_chunks::<4>().0) {
            word.store(u32::from_le_bytes(*chunk), Ordering::Relaxed);
        }
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// Audio thread: copies a consistent snapshot newer than `seen`.
    fn read_if_newer(&self, seen: &mut u32, out: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        let before = self.seq.load(Ordering::Acquire);
        if before == *seen || before & 1 == 1 {
            return false;
        }
        for (word, chunk) in self.words.iter().zip(out.as_chunks_mut::<4>().0) {
            *chunk = word.load(Ordering::Relaxed).to_le_bytes();
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != before {
            return false;
        }
        *seen = before;
        true
    }
}

/// Parameter values shared between the main and audio threads (f64 bits per slot).
pub struct SharedParams {
    values: [AtomicU64; MAX_PARAMS],
    latency: AtomicU32,
    /// Latest published meter bits (see [`METER_PARAM_ID`]).
    meter: AtomicU32,
    /// Extra non-parameter state bytes (e.g. sampler PCM) ferried from
    /// main-thread state loads to the next activation. Locked only on the
    /// main thread and during activation, never in `process`.
    extra: std::sync::Mutex<Vec<u8>>,
    /// Restart-free updates to the extra section (see [`Kernel::apply_live`]).
    live: LiveExtra,
    /// Whether an audio processor is currently active. A state load while
    /// inactive needs no restart: the next activation reads the new extra.
    active: std::sync::atomic::AtomicBool,
}

impl SharedParams {
    fn new(specs: &[ParamSpec]) -> Self {
        let values = std::array::from_fn(|index| {
            AtomicU64::new(specs.get(index).map_or(0.0, |spec| spec.default).to_bits())
        });
        Self {
            values,
            latency: AtomicU32::new(0),
            meter: AtomicU32::new(0),
            extra: std::sync::Mutex::new(Vec::new()),
            live: LiveExtra::new(),
            active: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn get(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Ordering::Relaxed))
    }

    fn set(&self, index: usize, value: f64) {
        self.values[index].store(value.to_bits(), Ordering::Relaxed);
    }

    fn set_latency(&self, latency: u32) {
        self.latency.store(latency, Ordering::Relaxed);
    }

    fn latency(&self) -> u32 {
        self.latency.load(Ordering::Relaxed)
    }

    fn set_meter(&self, value: u32) {
        self.meter.store(value, Ordering::Relaxed);
    }

    fn meter(&self) -> u32 {
        self.meter.load(Ordering::Relaxed)
    }

    fn set_extra(&self, bytes: Vec<u8>) {
        if let Ok(mut slot) = self.extra.lock() {
            *slot = bytes;
        }
    }

    fn extra_equals(&self, bytes: &[u8]) -> bool {
        self.extra.lock().is_ok_and(|slot| slot.as_slice() == bytes)
    }

    fn extra_bytes(&self) -> Vec<u8> {
        self.extra
            .lock()
            .map_or_else(|_| Vec::new(), |slot| slot.clone())
    }
}

impl PluginShared<'_> for SharedParams {}

/// Turns a [`Kernel`] into a CLAP plugin.
pub struct BuiltinPlugin<K>(PhantomData<K>);

pub struct BuiltinMainThread<'a, K> {
    shared: &'a SharedParams,
    host: HostMainThreadHandle<'a>,
    host_params: Option<HostParams>,
    _kernel: PhantomData<fn() -> K>,
}

pub struct BuiltinProcessor<'a, K> {
    kernel: K,
    shared: &'a SharedParams,
    host: HostAudioProcessorHandle<'a>,
    /// The host's `tail` extension, notified when the reported tail changes.
    host_tail: Option<HostTail>,
    /// Tail length last reported to (or computed for) the host, in frames.
    reported_tail: u32,
    /// Sustain pedal (CC 64) state: while `damper` is down, note-offs are
    /// latched into `sustained` instead of reaching the kernel.
    damper: bool,
    sustained: [bool; 128],
    params: [f32; MAX_PARAMS],
    /// Non-destructive host modulation offsets (PARAM_MOD), indexed like params.
    mod_offsets: [f32; MAX_PARAMS],
    effective_params: [f32; MAX_PARAMS],
    scratch: Box<[f32]>,
    sidechain_l: Box<[f32]>,
    sidechain_r: Box<[f32]>,
    /// Last applied live-extra sequence and its receive buffer.
    live_seen: u32,
    live_buf: Box<[u8; LIVE_EXTRA_BYTES]>,
}

impl<K> Drop for BuiltinProcessor<'_, K> {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Release);
    }
}

impl<K: Kernel> Plugin for BuiltinPlugin<K> {
    type AudioProcessor<'a> = BuiltinProcessor<'a, K>;
    type Shared<'a> = SharedParams;
    type MainThread<'a> = BuiltinMainThread<'a, K>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&SharedParams>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginLatency>()
            .register::<PluginParams>()
            .register::<PluginState>()
            .register::<PluginTail>();
        if K::INFO.instrument {
            builder.register::<PluginNotePorts>();
        }
    }
}

impl<K: Kernel> BuiltinPlugin<K> {
    pub(crate) fn instantiate<'a>(
        host_info: HostInfo<'a>,
        descriptor: &'a PluginDescriptor,
    ) -> clack_plugin::plugin::PluginInstance<'a> {
        clack_plugin::plugin::PluginInstance::new::<Self>(
            host_info,
            descriptor,
            |_host| Ok(SharedParams::new(K::INFO.params)),
            |host, shared| {
                let host_params = host.get_extension::<HostParams>();
                Ok(BuiltinMainThread {
                    shared,
                    host,
                    host_params,
                    _kernel: PhantomData,
                })
            },
        )
    }
}

fn apply_param_events<'e>(
    shared: &SharedParams,
    events: impl IntoIterator<Item = &'e UnknownEvent>,
    info: &PluginInfo,
    mut local: Option<&mut [f32; MAX_PARAMS]>,
) {
    for event in events {
        if let Some(CoreEventSpace::ParamValue(change)) = event.as_core_event()
            && let Some(id) = change.param_id()
            && let Some((index, spec)) = info.spec(id.get())
        {
            let value = spec.clamp(change.value());
            shared.set(index, value);
            if let Some(local) = local.as_deref_mut() {
                local[index] = value as f32;
            }
        }
    }
}

impl<'a, K: Kernel> PluginMainThread<'a, SharedParams> for BuiltinMainThread<'a, K> {}

impl<K: Kernel> PluginAudioPortsImpl for BuiltinMainThread<'_, K> {
    fn count(&self, is_input: bool) -> u32 {
        if is_input {
            (!K::INFO.instrument) as u32 + K::INFO.has_sidechain as u32
        } else {
            1
        }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        match (is_input, index) {
            (true, 0) if !K::INFO.instrument => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(0),
                    name: b"Input",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: Some(ClapId::new(0)),
                });
            }
            (true, 1) if K::INFO.has_sidechain => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(1),
                    name: b"Sidechain",
                    channel_count: 2,
                    flags: AudioPortFlags::empty(),
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: None,
                });
            }
            (false, 0) => {
                writer.set(&AudioPortInfo {
                    id: ClapId::new(0),
                    name: b"Output",
                    channel_count: 2,
                    flags: AudioPortFlags::IS_MAIN,
                    port_type: Some(AudioPortType::STEREO),
                    in_place_pair: (!K::INFO.instrument).then(|| ClapId::new(0)),
                });
            }
            _ => {}
        }
    }
}

impl<K: Kernel> PluginNotePortsImpl for BuiltinMainThread<'_, K> {
    fn count(&self, is_input: bool) -> u32 {
        u32::from(is_input && K::INFO.instrument)
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
        if index == 0 && PluginNotePortsImpl::count(self, is_input) == 1 {
            writer.set(&NotePortInfo {
                id: ClapId::new(0),
                name: b"Notes",
                supported_dialects: NoteDialects::CLAP | NoteDialects::MIDI,
                preferred_dialect: Some(NoteDialect::Clap),
            });
        }
    }
}

impl<K: Kernel> PluginMainThreadParams for BuiltinMainThread<'_, K> {
    fn count(&self) -> u32 {
        // Real params plus the hidden read-only meter parameter.
        K::INFO.params.len() as u32 + 1
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        if param_index as usize == K::INFO.params.len() {
            info.set(&ParamInfo {
                id: ClapId::new(METER_PARAM_ID),
                flags: ParamInfoFlags::IS_READONLY | ParamInfoFlags::IS_HIDDEN,
                cookie: Cookie::empty(),
                name: b"Meter",
                module: b"",
                min_value: 0.0,
                // Meter payloads exceed 1.0: dynamics GR in dB and the
                // drum voice bitmask (up to 2^16) must stay in range.
                max_value: 65536.0,
                default_value: 0.0,
            });
            return;
        }
        let Some(spec) = K::INFO.params.get(param_index as usize) else {
            return;
        };
        let mut flags = ParamInfoFlags::IS_AUTOMATABLE;
        if spec.stepped {
            flags |= ParamInfoFlags::IS_STEPPED;
        }
        info.set(&ParamInfo {
            id: ClapId::new(spec.id),
            flags,
            cookie: Cookie::empty(),
            name: spec.name.as_bytes(),
            module: b"",
            min_value: spec.min,
            max_value: spec.max,
            default_value: spec.default,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        if param_id.get() == METER_PARAM_ID {
            return Some(f64::from(f32::from_bits(self.shared.meter())));
        }
        K::INFO
            .spec(param_id.get())
            .map(|(index, _)| self.shared.get(index))
    }

    fn value_to_text(
        &self,
        param_id: ClapId,
        value: f64,
        writer: &mut ParamDisplayWriter,
    ) -> std::fmt::Result {
        let (_, spec) = K::INFO.spec(param_id.get()).ok_or(std::fmt::Error)?;
        spec.format(value, writer)
    }

    fn text_to_value(&self, param_id: ClapId, text: &CStr) -> Option<f64> {
        let (_, spec) = K::INFO.spec(param_id.get())?;
        spec.parse(text.to_str().ok()?)
    }

    fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
        apply_param_events(self.shared, input, &K::INFO, None);
    }
}

impl<K: Kernel> PluginLatencyImpl for BuiltinMainThread<'_, K> {
    fn get(&self) -> u32 {
        self.shared.latency()
    }
}

impl<K: Kernel> PluginStateImpl for BuiltinMainThread<'_, K> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        output.write_all(STATE_MAGIC)?;
        output.write_all(&(K::INFO.params.len() as u32).to_le_bytes())?;
        for (index, spec) in K::INFO.params.iter().enumerate() {
            output.write_all(&spec.id.to_le_bytes())?;
            output.write_all(&self.shared.get(index).to_le_bytes())?;
        }
        // Always emit the extra section, even when empty: an explicit
        // empty `ODX1` clears a previously loaded extra on load (e.g. Undo
        // restoring a sampler with no sample), while blobs written by
        // param-only presets carry no marker at all and stay
        // non-destructive.
        let extra = self.shared.extra_bytes();
        output.write_all(EXTRA_MAGIC)?;
        output.write_all(&(extra.len() as u32).to_le_bytes())?;
        output.write_all(&extra)?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut magic = [0_u8; 4];
        input.read_exact(&mut magic)?;
        if &magic != STATE_MAGIC {
            return Err(PluginError::Message("not an OverDAW plugin preset"));
        }
        let mut word = [0_u8; 4];
        input.read_exact(&mut word)?;
        let count = u32::from_le_bytes(word).min(1024);
        for _ in 0..count {
            let mut value = [0_u8; 8];
            input.read_exact(&mut word)?;
            input.read_exact(&mut value)?;
            // Unknown ids come from newer versions; skip them so old builds still load the rest.
            if let Some((index, spec)) = K::INFO.spec(u32::from_le_bytes(word)) {
                self.shared
                    .set(index, spec.clamp(f64::from_le_bytes(value)));
            }
        }
        if let Some(host_params) = &self.host_params {
            host_params.rescan(&self.host, ParamRescanFlags::VALUES);
        }
        // Optional trailing extra section (older blobs simply end above).
        // A blob without an extra section leaves any loaded extra untouched:
        // param-only presets must not clear e.g. a sampler's loaded sample.
        let mut magic = [0_u8; 4];
        if input.read_exact(&mut magic).is_ok() && &magic == EXTRA_MAGIC {
            let mut len_bytes = [0_u8; 4];
            if input.read_exact(&mut len_bytes).is_ok() {
                let len = u32::from_le_bytes(len_bytes) as usize;
                if len <= 64 * 1024 * 1024 {
                    let mut bytes = vec![0_u8; len];
                    if input.read_exact(&mut bytes).is_ok() {
                        // Kernels consume extra only at activation, so a
                        // changed extra section must re-activate the plug-in
                        // (in-place/live state loads otherwise stay silent) —
                        // unless the kernel can apply the change live.
                        if !self.shared.extra_equals(&bytes) {
                            let mut live = [0_u8; LIVE_EXTRA_BYTES];
                            let live_ok =
                                K::live_extra_delta(&self.shared.extra_bytes(), &bytes, &mut live);
                            self.shared.set_extra(bytes);
                            if live_ok {
                                self.shared.live.publish(&live);
                            } else if self.shared.active.load(Ordering::Acquire) {
                                self.host.request_restart();
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a, K: Kernel> PluginAudioProcessor<'a, SharedParams, BuiltinMainThread<'a, K>>
    for BuiltinProcessor<'a, K>
{
    fn activate(
        host: HostAudioProcessorHandle<'a>,
        _main_thread: &BuiltinMainThread<'a, K>,
        shared: &'a SharedParams,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        let max_frames = (audio_config.max_frames_count as usize).max(1);
        let mut kernel = K::new(audio_config.sample_rate as f32, max_frames);
        // Activation loads the latest extra in full, which supersedes any
        // live snapshot published before it.
        let live_seen = shared.live.seq.load(Ordering::Acquire) & !1;
        let extra = shared.extra_bytes();
        // Always deliver the extra, even when empty: kernels that need a
        // fallback for a manually inserted instance (GM Player with no
        // SoundFont stored yet) depend on seeing the empty case. Every
        // built-in kernel treats empty data as its fresh-insert state.
        kernel.load_extra(&extra);
        shared.set_latency(K::latency_samples(audio_config.sample_rate as f32));
        shared.active.store(true, Ordering::Release);
        let host_tail = host.get_extension::<HostTail>();
        let mut processor = Self {
            kernel,
            shared,
            host,
            host_tail,
            reported_tail: 0,
            damper: false,
            sustained: [false; 128],
            params: [0.0; MAX_PARAMS],
            mod_offsets: [0.0; MAX_PARAMS],
            effective_params: [0.0; MAX_PARAMS],
            scratch: vec![0.0; max_frames].into_boxed_slice(),
            sidechain_l: if K::INFO.has_sidechain {
                vec![0.0; max_frames].into_boxed_slice()
            } else {
                Vec::new().into_boxed_slice()
            },
            sidechain_r: if K::INFO.has_sidechain {
                vec![0.0; max_frames].into_boxed_slice()
            } else {
                Vec::new().into_boxed_slice()
            },
            live_seen,
            live_buf: Box::new([0; LIVE_EXTRA_BYTES]),
        };
        processor.reported_tail = processor.current_tail();
        Ok(processor)
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        if self
            .shared
            .live
            .read_if_newer(&mut self.live_seen, &mut self.live_buf)
        {
            self.kernel.apply_live(&self.live_buf);
        }
        for index in 0..K::INFO.params.len() {
            self.params[index] = self.shared.get(index) as f32;
        }
        // Publish current values into the kernel before any event runs, so
        // a note at sample 0 uses freshly loaded/edited parameters.
        compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
        self.kernel.sync_params(&self.effective_params[..]);
        // Hosts may call process with no buffers just to deliver parameter changes, so the
        // event loop below always runs, rendering into empty slices when there is no audio.
        // Copy the sidechain port (if declared and connected) into scratch
        // before borrowing the main port, so spans can be fed to the kernel.
        let mut sidechain_len = 0_usize;
        let mut sidechain_connected = false;
        if K::INFO.has_sidechain
            && let Some(sc_port) = audio.input_port(1)
        {
            // Explicit connection signalling: hosts mark an unconnected
            // sidechain port constant (silence), a connected one variable —
            // even when the connected source is momentarily silent.
            sidechain_connected = !sc_port.constant_mask().is_channel_constant(0);
            if let Some(sc) = sc_port
                .channels()
                .ok()
                .and_then(|channels| channels.into_f32())
            {
                sidechain_len = sc
                    .channel(0)
                    .map_or(0, |ch| ch.len().min(self.sidechain_l.len()));
                // Zero first so a mono/short sidechain port can never leave
                // stale samples from a previous block in either channel.
                self.sidechain_l[..sidechain_len].fill(0.0);
                self.sidechain_r[..sidechain_len].fill(0.0);
                if let Some(ch) = sc.channel(0) {
                    let n = sidechain_len.min(ch.len());
                    self.sidechain_l[..n].copy_from_slice(&ch[..n]);
                }
                if let Some(ch) = sc.channel(1) {
                    let n = sidechain_len.min(ch.len());
                    self.sidechain_r[..n].copy_from_slice(&ch[..n]);
                }
            }
        }
        if K::INFO.has_sidechain {
            self.kernel.set_sidechain_connected(sidechain_connected);
        }
        let mut port = audio.port_pair(0);
        let channels = match port.as_mut() {
            Some(port) => Some(port.channels()?.into_f32().ok_or(PluginError::Message(
                "OverDAW plugins process 32-bit audio only",
            ))?),
            None => None,
        };
        let frames = channels
            .as_ref()
            .map_or(0, |channels| channels.frames_count() as usize);
        let (left, right, mono): (&mut [f32], &mut [f32], bool) = match channels {
            Some(mut channels) => {
                let left = channel_output(channels.channel_pair(0), K::INFO.instrument);
                let right = channel_output(channels.channel_pair(1), K::INFO.instrument);
                match (left, right) {
                    (Some(left), Some(right)) => (left, right, false),
                    (Some(mono), None) | (None, Some(mono)) => {
                        let len = frames.min(self.scratch.len()).min(mono.len());
                        let scratch = &mut self.scratch[..len];
                        scratch.copy_from_slice(&mono[..len]);
                        (mono, scratch, true)
                    }
                    (None, None) => (Default::default(), Default::default(), false),
                }
            }
            None => (Default::default(), Default::default(), false),
        };
        let frames = frames.min(left.len()).min(right.len());
        if !K::INFO.instrument {
            // One shared input policy for every effect kernel, so no kernel
            // has to defend its feedback state on its own: non-finite samples
            // become silence and huge finite ones are clamped (+24 dBFS) before
            // they can overflow comb/delay/detector state to `Inf`/`NaN`.
            for sample in left[..frames].iter_mut().chain(right[..frames].iter_mut()) {
                *sample = if sample.is_finite() {
                    sample.clamp(-MAX_INPUT_SAMPLE, MAX_INPUT_SAMPLE)
                } else {
                    0.0
                };
            }
        }

        let mut cursor = 0;
        for event in events.input {
            let at = (event.header().time() as usize).min(frames);
            if at > cursor {
                if K::INFO.has_sidechain {
                    let end = at.min(sidechain_len);
                    let (sl, sr): (&[f32], &[f32]) = if cursor < end {
                        (
                            &self.sidechain_l[cursor..end],
                            &self.sidechain_r[cursor..end],
                        )
                    } else {
                        (&[], &[])
                    };
                    self.kernel.set_sidechain(sl, sr);
                }
                compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
                self.kernel.render(
                    &self.effective_params[..],
                    &mut left[cursor..at],
                    &mut right[cursor..at],
                );
                cursor = at;
            }
            handle_event(
                &mut self.kernel,
                self.shared,
                &mut self.params,
                &mut self.mod_offsets,
                &mut self.effective_params,
                &mut self.damper,
                &mut self.sustained,
                event,
            );
        }
        if frames > cursor {
            if K::INFO.has_sidechain {
                let end = frames.min(sidechain_len);
                let (sl, sr): (&[f32], &[f32]) = if cursor < end {
                    (
                        &self.sidechain_l[cursor..end],
                        &self.sidechain_r[cursor..end],
                    )
                } else {
                    (&[], &[])
                };
                self.kernel.set_sidechain(sl, sr);
            }
            compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
            self.kernel.render(
                &self.effective_params[..],
                &mut left[cursor..frames],
                &mut right[cursor..frames],
            );
        }
        if mono {
            // A mono port hears both sides (ping-pong echoes, panned drums), not just the left.
            for (l, r) in left[..frames].iter_mut().zip(&right[..frames]) {
                *l = 0.5 * (*l + *r);
            }
        }
        // Publish the live meter for host UIs (one relaxed atomic store).
        self.shared.set_meter(self.kernel.publish_meter());
        // Tell the host when a parameter edit changed the tail length
        // (a few float ops, no allocation; `changed` is an audio-thread call).
        let tail = self.kernel.tail_frames(&self.effective_params[..]);
        if tail != self.reported_tail {
            self.reported_tail = tail;
            if let Some(host_tail) = self.host_tail {
                host_tail.changed(&mut self.host);
            }
        }
        Ok(ProcessStatus::Continue)
    }

    fn reset(&mut self) {
        self.mod_offsets.fill(0.0);
        self.damper = false;
        self.sustained.fill(false);
        self.kernel.reset();
    }
}

fn channel_output(pair: Option<ChannelPair<'_, f32>>, instrument: bool) -> Option<&mut [f32]> {
    match pair? {
        ChannelPair::InputOnly(_) => None,
        ChannelPair::OutputOnly(output) => {
            output.fill(0.0);
            Some(output)
        }
        ChannelPair::InputOutput(input, output) => {
            if instrument {
                output.fill(0.0);
            } else {
                output.copy_from_slice(input);
            }
            Some(output)
        }
        ChannelPair::InPlace(output) => {
            if instrument {
                output.fill(0.0);
            }
            Some(output)
        }
    }
}

/// `effective = clamp(base + mod_offset, spec range)` per parameter.
fn compute_effective<K: Kernel>(
    params: &[f32; MAX_PARAMS],
    offsets: &[f32; MAX_PARAMS],
    out: &mut [f32; MAX_PARAMS],
) {
    for (index, spec) in K::INFO.params.iter().enumerate() {
        out[index] = (params[index] + offsets[index]).clamp(spec.min as f32, spec.max as f32);
    }
}

/// Note-off through the sustain pedal: while the damper is down the key
/// is latched in `sustained` and released when the pedal comes up.
fn dispatch_note_off<K: Kernel>(
    kernel: &mut K,
    damper: &mut bool,
    sustained: &mut [bool; 128],
    key: u8,
) {
    let key = key.min(127);
    if *damper && !kernel.handles_sustain() {
        sustained[usize::from(key)] = true;
    } else {
        kernel.note_off(key);
    }
}

/// Releases every pedal-latched key (pedal up transition).
fn release_sustained<K: Kernel>(kernel: &mut K, sustained: &mut [bool; 128]) {
    for (key, latched) in sustained.iter_mut().enumerate() {
        if *latched {
            *latched = false;
            kernel.note_off(key as u8);
        }
    }
}

fn clear_pedal(damper: &mut bool, sustained: &mut [bool; 128]) {
    *damper = false;
    sustained.fill(false);
}

#[allow(clippy::too_many_arguments)]
fn handle_event<K: Kernel>(
    kernel: &mut K,
    shared: &SharedParams,
    params: &mut [f32; MAX_PARAMS],
    mod_offsets: &mut [f32; MAX_PARAMS],
    effective_params: &mut [f32; MAX_PARAMS],
    damper: &mut bool,
    sustained: &mut [bool; 128],
    event: &UnknownEvent,
) {
    {
        match event.as_core_event() {
            Some(CoreEventSpace::NoteOn(note)) => {
                if let Match::Specific(key) = note.key() {
                    let key = key.min(127) as u8;
                    if note.velocity() > 0.0 {
                        // A re-struck key is no longer pedal-latched.
                        sustained[usize::from(key)] = false;
                        kernel.note_on(key, note.velocity() as f32);
                    } else {
                        dispatch_note_off(kernel, damper, sustained, key);
                    }
                }
            }
            Some(CoreEventSpace::NoteOff(note)) => match note.key() {
                Match::Specific(key) => {
                    dispatch_note_off(kernel, damper, sustained, key.min(127) as u8)
                }
                Match::All => {
                    // A match-all note-off is a panic, not 128 pedal latches:
                    // clear the pedal and release every key immediately.
                    clear_pedal(damper, sustained);
                    (0..128).for_each(|key| kernel.note_off(key as u8));
                }
            },
            Some(CoreEventSpace::NoteChoke(_)) => {
                clear_pedal(damper, sustained);
                kernel.choke();
            }
            Some(CoreEventSpace::ParamValue(_)) => {
                apply_param_events(shared, [event], &K::INFO, Some(params));
                compute_effective::<K>(params, mod_offsets, effective_params);
                kernel.sync_params(&effective_params[..]);
            }
            Some(CoreEventSpace::ParamMod(ev)) => {
                // Non-destructive: only the offset changes; the shared
                // (host-visible) parameter value is never touched.
                if let Some(param_id) = ev.param_id()
                    && ev.amount().is_finite()
                    && let Some((index, _)) = K::INFO.spec(param_id.get())
                {
                    mod_offsets[index] = ev.amount() as f32;
                    compute_effective::<K>(params, mod_offsets, effective_params);
                    kernel.sync_params(&effective_params[..]);
                }
            }
            Some(CoreEventSpace::Midi(midi)) => {
                let [status, data1, data2] = midi.data();
                match status & 0xF0 {
                    0x90 if data2 > 0 => {
                        let key = data1 & 0x7F;
                        sustained[usize::from(key)] = false;
                        kernel.note_on(key, f32::from(data2) / 127.0);
                    }
                    0x80 | 0x90 => dispatch_note_off(kernel, damper, sustained, data1 & 0x7F),
                    0xE0 => {
                        let bend = (i32::from(data2 & 0x7F) << 7 | i32::from(data1 & 0x7F)) - 8192;
                        kernel.pitch_bend(bend as f32 / 8192.0 * PITCH_BEND_RANGE);
                    }
                    0xB0 if data1 == 64 => {
                        if kernel.handles_sustain() {
                            // The kernel owns the pedal state; changing it
                            // here as well would double-latch note-offs.
                            kernel.control_change(64, data2 & 0x7F);
                        } else if data2 >= 64 {
                            *damper = true;
                        } else {
                            *damper = false;
                            release_sustained(kernel, sustained);
                        }
                    }
                    0xB0 if data1 == 121 => {
                        // Reset All Controllers: release latched keys, damper
                        // off, bend centered.
                        release_sustained(kernel, sustained);
                        clear_pedal(damper, sustained);
                        kernel.pitch_bend(0.0);
                    }
                    0xB0 if data1 == 120 => {
                        clear_pedal(damper, sustained);
                        kernel.choke();
                    }
                    0xB0 if data1 == 123 => {
                        clear_pedal(damper, sustained);
                        (0..128).for_each(|key| kernel.note_off(key));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl<K: Kernel> BuiltinProcessor<'_, K> {
    /// Tail for the latest shared parameter values plus any live modulation.
    /// Reads atomics into stack arrays only: safe on the main or audio thread.
    fn current_tail(&self) -> u32 {
        let mut params = [0.0_f32; MAX_PARAMS];
        for (index, value) in params.iter_mut().enumerate().take(K::INFO.params.len()) {
            *value = self.shared.get(index) as f32;
        }
        let mut effective = [0.0_f32; MAX_PARAMS];
        compute_effective::<K>(&params, &self.mod_offsets, &mut effective);
        self.kernel.tail_frames(&effective[..])
    }
}

impl<K: Kernel> PluginTailImpl for BuiltinProcessor<'_, K> {
    fn get(&self) -> TailLength {
        TailLength::from_raw(self.current_tail())
    }
}

impl<K: Kernel> PluginAudioProcessorParams for BuiltinProcessor<'_, K> {
    fn flush(&mut self, input: &InputEvents, _output: &mut OutputEvents) {
        apply_param_events(self.shared, input, &K::INFO, Some(&mut self.params));
        compute_effective::<K>(&self.params, &self.mod_offsets, &mut self.effective_params);
        self.kernel.sync_params(&self.effective_params[..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_mod_offsets_are_non_destructive_and_clamped() {
        // A test kernel reusing the compressor's specs shape: offset shifts
        // the effective value but the base params array is untouched.
        struct K;
        impl Kernel for K {
            const INFO: PluginInfo = PluginInfo {
                id: "org.overdaw.test.mod",
                name: "Test Mod",
                description: "",
                features: &[],
                instrument: false,
                has_sidechain: false,
                params: &[
                    ParamSpec::new(0, "Cutoff", 20.0, 20_000.0, 1000.0, Unit::Hertz),
                    ParamSpec::new(1, "Mix", 0.0, 1.0, 0.5, Unit::Percent),
                ],
            };
            fn new(_sr: f32, _max: usize) -> Self {
                Self
            }
            fn reset(&mut self) {}
            fn render(&mut self, _p: &[f32], _l: &mut [f32], _r: &mut [f32]) {}
        }
        let mut params = [0.0_f32; MAX_PARAMS];
        params[0] = 1000.0;
        params[1] = 0.5;
        let offsets = [
            50_000.0_f32,
            -0.25,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        let mut effective = [0.0_f32; MAX_PARAMS];
        compute_effective::<K>(&params, &offsets, &mut effective);
        assert_eq!(effective[0], 20_000.0, "clamped to spec max");
        assert_eq!(effective[1], 0.25);
        assert_eq!(params[0], 1000.0, "base value untouched (non-destructive)");
        assert_eq!(params[1], 0.5);
    }

    #[test]
    fn params_format_and_parse_round_trip() {
        let spec = ParamSpec::new(1, "Cutoff", 20.0, 20_000.0, 1000.0, Unit::Hertz);
        let mut text = String::new();
        spec.format(2500.0, &mut text).unwrap();
        assert_eq!(text, "2.50 kHz");
        assert_eq!(spec.parse(&text), Some(2500.0));
        assert_eq!(spec.parse("50000"), Some(20_000.0));

        let mix = ParamSpec::new(2, "Mix", 0.0, 1.0, 0.5, Unit::Percent);
        assert_eq!(mix.parse("25 %"), Some(0.25));
        let ms = ParamSpec::new(3, "Release", 1.0, 2000.0, 100.0, Unit::Milliseconds);
        assert_eq!(ms.parse("0.5 s"), Some(500.0));
        assert_eq!(ms.parse("250 ms"), Some(250.0));
        let stepped = ParamSpec::new(4, "Ratio", 1.0, 8.0, 2.0, Unit::Multiplier).stepped();
        assert_eq!(stepped.clamp(2.6), 3.0);
        assert_eq!(stepped.clamp(f64::NAN), 2.0);
    }

    #[test]
    fn sustain_pedal_holds_fm_keys_until_pedal_up() {
        use crate::keys::FmKeys;

        let params: Vec<f32> = FmKeys::INFO
            .params
            .iter()
            .map(|spec| spec.default as f32)
            .collect();
        let mut keys = FmKeys::new(48_000.0, 512);
        let mut damper = false;
        let mut sustained = [false; 128];
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let render_peak = |keys: &mut FmKeys, left: &mut [f32], right: &mut [f32]| {
            left.fill(0.0);
            right.fill(0.0);
            keys.render(&params, left, right);
            left.iter()
                .chain(right.iter())
                .fold(0.0_f32, |peak, s| peak.max(s.abs()))
        };

        assert!(!damper);
        keys.note_on(60, 1.0);
        assert!(render_peak(&mut keys, &mut left, &mut right) > 0.01);

        // CC 64 down (127): the note-off latches instead of releasing.
        damper = true;
        dispatch_note_off(&mut keys, &mut damper, &mut sustained, 60);
        assert!(sustained[60]);
        assert!(
            render_peak(&mut keys, &mut left, &mut right) > 0.01,
            "held by the pedal"
        );

        // CC 64 up (0): sustained keys finally release and decay away.
        damper = false;
        assert!(!damper);
        release_sustained(&mut keys, &mut sustained);
        assert!(!sustained[60]);
        for _ in 0..200 {
            render_peak(&mut keys, &mut left, &mut right);
        }
        assert!(
            render_peak(&mut keys, &mut left, &mut right) < 0.01,
            "released on pedal up"
        );
    }
}
````

### FILE `crates/daw-plugins/src/host_api.rs` (356 lines, 13.3 KB)

````rust
//! Curated host-facing plug-in API.
//!
//! The UI and engine must not hand-parse built-in state blobs or rely on
//! positional parameter numbers. This module names the stable parameter ids
//! and exposes the read-only helpers both sides need.

/// Param values keyed by CLAP id, in any order.
pub type ParamValues<'a> = &'a [(u32, f64)];

/// One curated built-in plug-in preset: parameter overrides by CLAP id.
pub struct BuiltinPreset {
    pub name: &'static str,
    pub params: &'static [(u32, f64)],
}

/// Built-in presets for `plugin_id`, in display order (device-card pills).
#[must_use]
pub fn builtin_presets_for(plugin_id: &str) -> Vec<BuiltinPreset> {
    crate::presets::factory_presets_for(plugin_id)
        .into_iter()
        .map(|preset| BuiltinPreset {
            name: preset.name,
            params: preset.params,
        })
        .collect()
}

/// Built-in EQ parameter ids (see `eq::PARAMS`).
pub mod eq {
    pub const HP_ON: u32 = 0;
    pub const HP_FREQ: u32 = 1;
    pub const LOW_FREQ: u32 = 2;
    pub const LOW_GAIN: u32 = 3;
    pub const LOW_MID_FREQ: u32 = 4;
    pub const LOW_MID_GAIN: u32 = 5;
    pub const LOW_MID_Q: u32 = 6;
    pub const HIGH_MID_FREQ: u32 = 7;
    pub const HIGH_MID_GAIN: u32 = 8;
    pub const HIGH_MID_Q: u32 = 9;
    pub const HIGH_FREQ: u32 = 10;
    pub const HIGH_GAIN: u32 = 11;
    pub const LP_ON: u32 = 12;
    pub const LP_FREQ: u32 = 13;
    pub const OUTPUT: u32 = 14;

    /// Magnitude response of the built-in EQ at `freq_hz`, in dB.
    #[must_use]
    pub fn response_db(values: super::ParamValues<'_>, freq_hz: f32, sample_rate: f32) -> f64 {
        use crate::dsp;
        let by_id = |id: u32, fallback: f64| {
            values
                .iter()
                .find(|(param, _)| *param == id)
                .map_or(fallback, |(_, value)| *value) as f32
        };
        let mut bands: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
        if by_id(HP_ON, 0.0) >= 0.5 {
            bands.push(dsp::highpass_coeffs(
                by_id(HP_FREQ, 80.0),
                core::f32::consts::FRAC_1_SQRT_2,
                sample_rate,
            ));
        }
        bands.push(dsp::low_shelf_coeffs(
            by_id(LOW_FREQ, 100.0),
            by_id(LOW_GAIN, 0.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
        bands.push(dsp::peaking_coeffs(
            by_id(LOW_MID_FREQ, 400.0),
            by_id(LOW_MID_GAIN, 0.0),
            by_id(LOW_MID_Q, 1.0),
            sample_rate,
        ));
        bands.push(dsp::peaking_coeffs(
            by_id(HIGH_MID_FREQ, 2500.0),
            by_id(HIGH_MID_GAIN, 0.0),
            by_id(HIGH_MID_Q, 1.0),
            sample_rate,
        ));
        bands.push(dsp::high_shelf_coeffs(
            by_id(HIGH_FREQ, 8000.0),
            by_id(HIGH_GAIN, 0.0),
            core::f32::consts::FRAC_1_SQRT_2,
            sample_rate,
        ));
        if by_id(LP_ON, 0.0) >= 0.5 {
            bands.push(dsp::lowpass_coeffs(
                by_id(LP_FREQ, 16_000.0),
                core::f32::consts::FRAC_1_SQRT_2,
                sample_rate,
            ));
        }
        let w = 2.0 * core::f64::consts::PI * f64::from(freq_hz.max(1.0)) / f64::from(sample_rate);
        let (s1, c1) = (w.sin(), w.cos());
        let (s2, c2) = ((2.0 * w).sin(), (2.0 * w).cos());
        let mut total_db = f64::from(by_id(OUTPUT, 0.0));
        for (b0, b1, b2, a1, a2) in bands {
            let num_re = b0 + b1 * c1 + b2 * c2;
            let num_im = -(b1 * s1 + b2 * s2);
            let den_re = 1.0 + a1 * c1 + a2 * c2;
            let den_im = -(a1 * s1 + a2 * s2);
            let mag = (num_re * num_re + num_im * num_im).sqrt()
                / (den_re * den_re + den_im * den_im).sqrt().max(1e-12);
            total_db += 20.0 * mag.log10();
        }
        total_db
    }
}

/// Built-in dynamics parameter ids.
pub mod dynamics {
    pub const COMPRESSOR_THRESHOLD: u32 = 0;
    pub const COMPRESSOR_RATIO: u32 = 1;
    pub const COMPRESSOR_KNEE: u32 = 4;
    pub const COMPRESSOR_MAKEUP: u32 = 5;
    pub const LIMITER_DRIVE: u32 = 0;
    pub const LIMITER_CEILING: u32 = 1;
}

/// Sampler state helpers.
pub mod sampler {
    /// Min/max peaks per bucket from a sampler state blob (finds the `ODS1`
    /// payload): `sr u32, frames u32, interleaved f32 (L,R)`.
    #[must_use]
    pub fn peaks(blob: &[u8], buckets: usize) -> Vec<(f32, f32)> {
        let Some(pos) = blob.windows(4).position(|w| w == b"ODS1") else {
            return Vec::new();
        };
        let data = &blob[pos + 4..];
        if data.len() < 8 {
            return Vec::new();
        }
        let frames = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let pcm = &data[8..];
        let usable = frames.min(pcm.len() / 8);
        if usable == 0 {
            return Vec::new();
        }
        let read = |frame: usize| -> (f32, f32) {
            let off = frame * 8;
            (
                f32::from_le_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]),
                f32::from_le_bytes([pcm[off + 4], pcm[off + 5], pcm[off + 6], pcm[off + 7]]),
            )
        };
        let mut out = Vec::with_capacity(buckets);
        for i in 0..buckets {
            let from = usable * i / buckets;
            let to = (usable * (i + 1) / buckets).max(from + 1).min(usable);
            let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
            for frame in from..to {
                let (l, r) = read(frame);
                let mono = (l + r) * 0.5;
                lo = lo.min(mono);
                hi = hi.max(mono);
            }
            out.push((lo.clamp(-1.0, 1.0), hi.clamp(-1.0, 1.0)));
        }
        out
    }
}

/// Track-filter response helper (the audible filter is the engine's SVF
/// low-pass; `resonance` `0..=0.95` maps to Q exactly as the engine does).
pub mod filter {
    /// Filter mode for [`response_db`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FilterMode {
        LowPass,
        HighPass,
        BandPass,
    }

    /// Magnitude response (dB) of a one-pole-pair filter at `freq_hz`,
    /// computed from RBJ biquad coefficients like [`super::eq::response_db`].
    #[must_use]
    pub fn response_db(
        mode: FilterMode,
        cutoff_hz: f32,
        resonance: f32,
        freq_hz: f32,
        sample_rate: f32,
    ) -> f64 {
        use crate::dsp;
        let q = 0.707 + f64::from(resonance.clamp(0.0, 0.95)) * 9.3;
        let (b0, b1, b2, a1, a2) = match mode {
            FilterMode::LowPass => dsp::lowpass_coeffs(cutoff_hz, q as f32, sample_rate),
            FilterMode::HighPass => dsp::highpass_coeffs(cutoff_hz, q as f32, sample_rate),
            FilterMode::BandPass => {
                // RBJ constant-skirt-gain bandpass, a0-normalized.
                let w0 = 2.0 * core::f64::consts::PI * f64::from(cutoff_hz.max(1.0))
                    / f64::from(sample_rate.max(1.0));
                let alpha = w0.sin() / (2.0 * q);
                let a0 = 1.0 + alpha;
                (
                    alpha / a0,
                    0.0,
                    -alpha / a0,
                    -2.0 * w0.cos() / a0,
                    (1.0 - alpha) / a0,
                )
            }
        };
        let w = 2.0 * core::f64::consts::PI * f64::from(freq_hz.max(1.0))
            / f64::from(sample_rate.max(1.0));
        let (s1, c1) = (w.sin(), w.cos());
        let (s2, c2) = ((2.0 * w).sin(), (2.0 * w).cos());
        let num_re = b0 + b1 * c1 + b2 * c2;
        let num_im = -(b1 * s1 + b2 * s2);
        let den_re = 1.0 + a1 * c1 + a2 * c2;
        let den_im = -(a1 * s1 + a2 * s2);
        let mag = (num_re * num_re + num_im * num_im).sqrt()
            / (den_re * den_re + den_im * den_im).sqrt().max(1e-12);
        20.0 * mag.max(1e-12).log10()
    }
}

/// Envelope curve helper for device-card graphs.
pub mod envelope {
    /// Normalized ADSR points `(x, y)` in `[0, 1]²`: attack→peak, decay→
    /// sustain, a sustain plateau holding 25% of the visual width, then
    /// release→0. Attack/decay/release share the remaining width in
    /// proportion to their seconds.
    #[must_use]
    pub fn adsr_curve_points(
        attack_secs: f32,
        decay_secs: f32,
        sustain_level: f32,
        release_secs: f32,
    ) -> [(f32, f32); 5] {
        let clamp_time = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        let attack = clamp_time(attack_secs);
        let decay = clamp_time(decay_secs);
        let release = clamp_time(release_secs);
        let sustain = if sustain_level.is_finite() {
            sustain_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let total = attack + decay + release;
        let (xa, xd) = if total > 0.0 {
            let scale = 0.75 / total;
            (attack * scale, (attack + decay) * scale)
        } else {
            (0.25, 0.5)
        };
        [
            (0.0, 0.0),
            (xa, 1.0),
            (xd, sustain),
            (xd + 0.25, sustain),
            (1.0, 0.0),
        ]
    }
}

/// Drum-rack state codec, re-exported under the curated name.
pub mod drum_rack {
    pub use crate::drum_rack::{
        DrumPadMeta, clear_pad_in_state, decode_pad_peaks, parse_pad_metas, update_pad_in_state,
    };
}

#[cfg(test)]
mod tests {
    use super::{envelope, filter::FilterMode};
    use crate::framework::Kernel;
    use crate::{Compressor, Drums, Eq};

    #[test]
    fn builtin_presets_validate_against_live_param_specs() {
        // Every curated preset param must exist on the live plug-in and sit
        // inside its declared range (the same specs `list_params` serves).
        for (plugin_id, specs) in [
            (Drums::INFO.id, Drums::INFO.params),
            (Compressor::INFO.id, Compressor::INFO.params),
            (Eq::INFO.id, Eq::INFO.params),
        ] {
            let presets = super::builtin_presets_for(plugin_id);
            assert!(!presets.is_empty(), "{plugin_id} needs presets");
            for preset in &presets {
                assert!(!preset.params.is_empty(), "{} empty", preset.name);
                for (id, value) in preset.params {
                    let spec = specs
                        .iter()
                        .find(|spec| spec.id == *id)
                        .unwrap_or_else(|| panic!("{}: param {id} missing", preset.name));
                    assert!(
                        *value >= spec.min && *value <= spec.max,
                        "{} param {}={value} outside {}..={}",
                        preset.name,
                        spec.name,
                        spec.min,
                        spec.max
                    );
                }
            }
        }
        // Drum kits include the Studio starter kit.
        let drums = super::builtin_presets_for(Drums::INFO.id);
        assert!(
            drums.iter().any(|preset| preset.name == "Studio Kit"),
            "drums presets: {:?}",
            drums.iter().map(|p| p.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn filter_response_passband_flat_stopband_rolloff_and_peak() {
        let sr = 48_000.0;
        // Low-pass: flat in the passband, rolled off well above cutoff.
        let pass = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 100.0, sr);
        assert!(pass.abs() < 0.5, "passband {pass} dB");
        let stop = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 16_000.0, sr);
        assert!(stop < -24.0, "stopband {stop} dB");
        // High-pass mirrors it.
        let hp_pass = super::filter::response_db(FilterMode::HighPass, 1_000.0, 0.0, 16_000.0, sr);
        assert!(hp_pass.abs() < 0.5, "hp passband {hp_pass} dB");
        let hp_stop = super::filter::response_db(FilterMode::HighPass, 1_000.0, 0.0, 60.0, sr);
        assert!(hp_stop < -24.0, "hp stopband {hp_stop} dB");
        // Higher resonance raises the peak near cutoff.
        let calm = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.0, 1_000.0, sr);
        let hot = super::filter::response_db(FilterMode::LowPass, 1_000.0, 0.9, 1_000.0, sr);
        assert!(hot > calm + 6.0, "resonant peak {hot} vs {calm} dB");
        // Bandpass peaks at the center frequency.
        let center = super::filter::response_db(FilterMode::BandPass, 1_000.0, 0.2, 1_000.0, sr);
        let off = super::filter::response_db(FilterMode::BandPass, 1_000.0, 0.2, 100.0, sr);
        assert!(center > off + 10.0, "bandpass center {center} vs {off} dB");
    }

    #[test]
    fn adsr_curve_points_are_normalized_and_end_at_zero() {
        let points = envelope::adsr_curve_points(0.01, 0.2, 0.6, 0.3);
        assert_eq!(points[0], (0.0, 0.0));
        assert_eq!(points[4].1, 0.0, "release ends at silence");
        assert_eq!(points[1].1, 1.0);
        assert_eq!(points[2].1, 0.6);
        assert_eq!(points[3].1, 0.6);
        for window in points.windows(2) {
            assert!(window[1].0 >= window[0].0, "x monotonic: {points:?}");
        }
        for (x, y) in points {
            assert!(
                (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                "{x},{y}"
            );
            assert!(x.is_finite() && y.is_finite());
        }
        // Degenerate times still produce a valid curve.
        let flat = envelope::adsr_curve_points(0.0, 0.0, 2.0, 0.0);
        assert_eq!(flat[4], (1.0, 0.0));
        assert!(flat.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
    }
}
````

### FILE `crates/daw-plugins/src/presets.rs` (315 lines, 9.4 KB)

````rust
//! Factory presets for the built-in plug-ins: curated parameter override
//! lists, applied through [`crate::preset_state`] as ordinary state blobs.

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
    // Delay: Time 0, Feedback 1, Ping-pong 2, Tone 3, Mix 4.
    FactoryPreset {
        plugin_id: DELAY,
        name: "Slapback",
        params: &[(0, 110.0), (1, 0.15), (4, 0.3)],
    },
    FactoryPreset {
        plugin_id: DELAY,
        name: "Dotted Eighth",
        params: &[(0, 500.0), (1, 0.45), (3, 4500.0), (4, 0.35)],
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
````

### FILE `crates/daw-plugins/src/dsp.rs` (347 lines, 9.3 KB)

````rust
//! Small DSP building blocks shared by the built-in plugins.

use std::f32::consts::{PI, TAU};

#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-9).log10()
}

#[inline]
pub fn midi_to_hz(key: f32) -> f32 {
    440.0 * 2.0_f32.powf((key - 69.0) / 12.0)
}

/// Per-sample multiplier that makes an exponential envelope fall by 60 dB over `seconds`.
#[inline]
pub fn decay_coefficient(seconds: f32, sample_rate: f32) -> f32 {
    (-6.9078 / (seconds.max(1e-4) * sample_rate)).exp()
}

/// One-pole coefficient that reaches ~63 % of a step after `seconds`.
#[inline]
pub fn smoothing_coefficient(seconds: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (seconds.max(1e-5) * sample_rate)).exp()
}

#[inline]
pub fn sine(phase: f32) -> f32 {
    (phase * TAU).sin()
}

/// Cheap white noise (xorshift32), deterministic so renders are repeatable.
#[derive(Clone, Copy)]
pub struct Noise(u32);

impl Noise {
    pub const fn new(seed: u32) -> Self {
        Self(if seed == 0 { 0x9E37_79B9 } else { seed })
    }

    #[inline]
    pub fn sample(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// Topology-preserving-transform state-variable filter.
#[derive(Clone, Copy, Default)]
pub struct Svf {
    ic1: f32,
    ic2: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
}

pub struct SvfOut {
    pub low: f32,
    pub band: f32,
    pub high: f32,
}

impl Svf {
    pub fn new(cutoff: f32, q: f32, sample_rate: f32) -> Self {
        let mut filter = Self::default();
        filter.set(cutoff, q, sample_rate);
        filter
    }

    pub fn set(&mut self, cutoff: f32, q: f32, sample_rate: f32) {
        let sample_rate = sample_rate.max(1.0);
        let hi = (sample_rate * 0.49).max(1.0);
        let cutoff = cutoff.clamp(10.0_f32.min(hi), hi);
        let g = (PI * cutoff / sample_rate).tan();
        self.k = 1.0 / q.max(0.05);
        self.a1 = 1.0 / (1.0 + g * (g + self.k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }

    #[inline]
    pub fn process(&mut self, input: f32) -> SvfOut {
        let v3 = input - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        SvfOut {
            low: v2,
            band: v1,
            high: input - self.k * v1 - v2,
        }
    }

    pub fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

/// Parameter smoother so knob moves and automation never click.
#[derive(Clone, Copy)]
pub struct Smoothed {
    value: f32,
    coefficient: f32,
}

impl Smoothed {
    pub fn new(seconds: f32, sample_rate: f32) -> Self {
        Self {
            value: f32::NAN,
            coefficient: smoothing_coefficient(seconds, sample_rate),
        }
    }

    #[inline]
    pub fn next(&mut self, target: f32) -> f32 {
        if self.value.is_nan() {
            self.value = target;
        }
        self.value += (target - self.value) * self.coefficient;
        self.value
    }

    pub fn reset(&mut self) {
        self.value = f32::NAN;
    }
}

/// Stereo Direct-Form-II-transposed biquad with f64 state (low-frequency
/// numerical precision, no limit-cycle noise). One coefficient set serves
/// both channels; each channel keeps its own delay state.
#[derive(Clone, Copy)]
pub struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_left: f64,
    z2_left: f64,
    z1_right: f64,
    z2_right: f64,
}

impl Default for StereoBiquad {
    fn default() -> Self {
        Self::new()
    }
}

impl StereoBiquad {
    /// Identity filter (b0 = 1, everything else 0): passes audio unchanged.
    pub fn new() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_left: 0.0,
            z2_left: 0.0,
            z1_right: 0.0,
            z2_right: 0.0,
        }
    }

    pub fn set_coeffs(&mut self, coeffs: (f64, f64, f64, f64, f64)) {
        (self.b0, self.b1, self.b2, self.a1, self.a2) = coeffs;
    }

    pub fn reset(&mut self) {
        self.z1_left = 0.0;
        self.z2_left = 0.0;
        self.z1_right = 0.0;
        self.z2_right = 0.0;
    }

    #[inline]
    fn process_channel(
        coeffs: (f64, f64, f64, f64, f64),
        input: f32,
        z1: &mut f64,
        z2: &mut f64,
    ) -> f32 {
        let (b0, b1, b2, a1, a2) = coeffs;
        let x = f64::from(input);
        let y = b0 * x + *z1;
        *z1 = b1 * x - a1 * y + *z2;
        *z2 = b2 * x - a2 * y;
        y as f32
    }

    #[inline]
    pub fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        let coeffs = (self.b0, self.b1, self.b2, self.a1, self.a2);
        let left = Self::process_channel(coeffs, left, &mut self.z1_left, &mut self.z2_left);
        let right = Self::process_channel(coeffs, right, &mut self.z1_right, &mut self.z2_right);
        (left, right)
    }
}

fn normalize(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> (f64, f64, f64, f64, f64) {
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

fn shelf_alpha(freq: f64, sample_rate: f64, q: f64) -> (f64, f64) {
    let w0 = 2.0 * core::f64::consts::PI * freq / sample_rate;
    (w0, w0.sin() / (2.0 * q))
}

/// RBJ high-pass coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn highpass_coeffs(freq: f32, q: f32, sample_rate: f32) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    normalize(
        (1.0 + cos) / 2.0,
        -(1.0 + cos),
        (1.0 + cos) / 2.0,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

/// RBJ low-pass coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn lowpass_coeffs(freq: f32, q: f32, sample_rate: f32) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    normalize(
        (1.0 - cos) / 2.0,
        1.0 - cos,
        (1.0 - cos) / 2.0,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

/// RBJ peaking-EQ coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn peaking_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    normalize(
        1.0 + alpha * a,
        -2.0 * cos,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cos,
        1.0 - alpha / a,
    )
}

/// RBJ low-shelf coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn low_shelf_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    let two_sqrt_a_alpha = 2.0 * alpha * a.sqrt();
    normalize(
        a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
        a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha,
        -2.0 * ((a - 1.0) + (a + 1.0) * cos),
        (a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha,
    )
}

/// RBJ high-shelf coefficients `(b0, b1, b2, a1, a2)`, a0-normalized.
pub fn high_shelf_coeffs(
    freq: f32,
    gain_db: f32,
    q: f32,
    sample_rate: f32,
) -> (f64, f64, f64, f64, f64) {
    let (w0, alpha) = shelf_alpha(f64::from(freq), f64::from(sample_rate), f64::from(q));
    let cos = w0.cos();
    let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
    let two_sqrt_a_alpha = 2.0 * alpha * a.sqrt();
    normalize(
        a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
        a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha,
        2.0 * ((a - 1.0) - (a + 1.0) * cos),
        (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svf_lowpass_passes_dc_and_highpass_blocks_it() {
        let mut filter = Svf::new(1000.0, 0.707, 48_000.0);
        let mut out = SvfOut {
            low: 0.0,
            band: 0.0,
            high: 0.0,
        };
        for _ in 0..4800 {
            out = filter.process(1.0);
        }
        assert!((out.low - 1.0).abs() < 1e-3);
        assert!(out.high.abs() < 1e-3);
    }

    #[test]
    fn decay_coefficient_reaches_minus_sixty_db() {
        let coefficient = decay_coefficient(0.5, 1000.0);
        let level = coefficient.powi(500);
        assert!((gain_to_db(level) + 60.0).abs() < 0.1);
    }

    #[test]
    fn svf_set_survives_degenerate_sample_rates() {
        let mut filter = Svf::new(1000.0, 0.707, 10.0);
        let out = filter.process(0.5);
        assert!(out.low.is_finite() && out.band.is_finite() && out.high.is_finite());
        filter.set(1000.0, 0.707, 0.0);
        assert!(filter.process(0.5).low.is_finite());
    }
}
````

### FILE `crates/daw-plugins/src/drum_rack.rs` (1193 lines, 40.4 KB)

````rust
//! OverDAW Drum Rack: a 4×4 multi-sample drum instrument.
//!
//! Sixteen pads are triggered by MIDI keys 36..=51. Each pad carries its own
//! stereo PCM, gain, pan, pitch, trim, decay, reverse/one-shot flags and
//! choke group. The rack state travels inside the plug-in's `ODX1` extra
//! section so loading a project restores every sample without external files.

use clack_plugin::plugin::features::{DRUM, DRUM_MACHINE, INSTRUMENT, STEREO};

use crate::dsp::{Svf, db_to_gain, decay_coefficient};
use crate::framework::{Kernel, LIVE_EXTRA_BYTES, ParamSpec, PluginInfo, Unit};

pub const PAD_COUNT: usize = 16;
pub const RACK_BASE_KEY: u8 = 36;
pub const MAX_PAD_FRAMES: usize = 480_000;
pub const MAX_RACK_TOTAL_FRAMES: usize = 4_000_000;
pub const DRUM_RACK_MAGIC: &[u8; 4] = b"ODDR";
pub const DRUM_RACK_VERSION: u16 = 1;

const DRIVE: usize = 16;
const CUTOFF: usize = 17;
const RESONANCE: usize = 18;
const MASTER_LEVEL: usize = 19;
const MAX_VOICES: usize = 24;
const MAX_NAME_LEN: usize = 64;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Pad 1 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(1, "Pad 2 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(2, "Pad 3 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(3, "Pad 4 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(4, "Pad 5 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(5, "Pad 6 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Pad 7 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(7, "Pad 8 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(8, "Pad 9 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(9, "Pad 10 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(10, "Pad 11 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(11, "Pad 12 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(12, "Pad 13 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(13, "Pad 14 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(14, "Pad 15 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(15, "Pad 16 Level", -24.0, 6.0, 0.0, Unit::Decibels),
    ParamSpec::new(16, "Drive", 0.0, 1.0, 0.0, Unit::Percent),
    ParamSpec::new(17, "Filter Cutoff", 40.0, 20000.0, 20000.0, Unit::Hertz),
    ParamSpec::new(18, "Filter Res", 0.0, 0.9, 0.0, Unit::Plain),
    ParamSpec::new(19, "Master Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Pad configuration without PCM, for fast UI inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct DrumPadMeta {
    pub name: String,
    pub gain_db: f32,
    pub pan: f32,
    pub pitch_semitones: f32,
    pub start_frac: f32,
    pub end_frac: f32,
    pub decay_secs: f32,
    pub one_shot: bool,
    pub reverse: bool,
    pub muted: bool,
    pub solo: bool,
    pub choke_group: u8,
    pub sample_rate: u32,
    pub frame_count: u32,
}

impl Default for DrumPadMeta {
    fn default() -> Self {
        Self {
            name: String::new(),
            gain_db: 0.0,
            pan: 0.0,
            pitch_semitones: 0.0,
            start_frac: 0.0,
            end_frac: 1.0,
            decay_secs: 0.0,
            one_shot: true,
            reverse: false,
            muted: false,
            solo: false,
            choke_group: 0,
            sample_rate: 0,
            frame_count: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PadData {
    meta: DrumPadMeta,
    /// Interleaved stereo PCM.
    pcm: Vec<f32>,
}

/// The `ODX1` extra payload inside a full `ODP1` state blob.
fn extra_section(state: &[u8]) -> Option<&[u8]> {
    if state.starts_with(DRUM_RACK_MAGIC) {
        return Some(state);
    }
    if state.len() >= 8 && &state[..4] == b"ODP1" {
        let count = u32::from_le_bytes(state[4..8].try_into().ok()?) as usize;
        let params_end = 8usize.checked_add(count.checked_mul(12)?)?;
        if state.len() < params_end + 8 || &state[params_end..params_end + 4] != b"ODX1" {
            return None;
        }
        let len =
            u32::from_le_bytes(state[params_end + 4..params_end + 8].try_into().ok()?) as usize;
        let start = params_end + 8;
        return state.get(start..start.checked_add(len)?);
    }
    None
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

fn parse_rack(extra: &[u8]) -> Option<[PadData; PAD_COUNT]> {
    let mut reader = Reader::new(extra);
    if reader.take(4)? != DRUM_RACK_MAGIC {
        return None;
    }
    let version = reader.u16()?;
    if version != DRUM_RACK_VERSION {
        return None;
    }
    let pad_count = usize::from(reader.u8()?);
    let _reserved = reader.u8()?;
    let mut pads: [PadData; PAD_COUNT] = std::array::from_fn(|_| PadData::default());
    let mut total_frames = 0usize;
    for pad in pads.iter_mut().take(pad_count.min(PAD_COUNT)) {
        let name_len = usize::from(reader.u8()?);
        if name_len > MAX_NAME_LEN {
            return None;
        }
        let name = String::from_utf8_lossy(reader.take(name_len)?).into_owned();
        let gain_db = reader.f32()?;
        let pan = reader.f32()?;
        let pitch_semitones = reader.f32()?;
        let start_frac = reader.f32()?;
        let end_frac = reader.f32()?;
        let decay_secs = reader.f32()?;
        let flags = reader.u8()?;
        let choke_group = reader.u8()?;
        let sample_rate = reader.u32()?;
        let frame_count = reader.u32()? as usize;
        if frame_count > MAX_PAD_FRAMES
            || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
        {
            return None;
        }
        let mut pcm = Vec::with_capacity(frame_count * 2);
        for _ in 0..frame_count * 2 {
            let value = reader.f32()?;
            pcm.push(if value.is_finite() { value } else { 0.0 });
        }
        total_frames += frame_count;
        pad.meta = DrumPadMeta {
            name,
            gain_db: if gain_db.is_finite() { gain_db } else { 0.0 },
            pan: if pan.is_finite() { pan } else { 0.0 },
            pitch_semitones: if pitch_semitones.is_finite() {
                pitch_semitones
            } else {
                0.0
            },
            start_frac: if start_frac.is_finite() {
                start_frac
            } else {
                0.0
            },
            end_frac: if end_frac.is_finite() { end_frac } else { 1.0 },
            decay_secs: if decay_secs.is_finite() {
                decay_secs
            } else {
                0.0
            },
            one_shot: flags & 0x01 != 0,
            reverse: flags & 0x02 != 0,
            muted: flags & 0x04 != 0,
            solo: flags & 0x08 != 0,
            choke_group: choke_group.min(4),
            sample_rate,
            frame_count: frame_count as u32,
        };
        pad.pcm = pcm;
    }
    Some(pads)
}

/// Header-only parser: reads every pad's metadata and skips its PCM slice
/// without copying audio.
fn parse_pad_metas_extra(extra: &[u8]) -> Option<[DrumPadMeta; PAD_COUNT]> {
    parse_pad_layout(extra).map(|layout| layout.map(|(meta, _)| meta))
}

/// Header-only parser returning every pad's metadata plus the byte range of
/// its PCM inside `extra` (empty for pads past the stored count).
fn parse_pad_layout(extra: &[u8]) -> Option<[(DrumPadMeta, std::ops::Range<usize>); PAD_COUNT]> {
    let mut reader = Reader::new(extra);
    if reader.take(4)? != DRUM_RACK_MAGIC {
        return None;
    }
    if reader.u16()? != DRUM_RACK_VERSION {
        return None;
    }
    let pad_count = usize::from(reader.u8()?);
    let _reserved = reader.u8()?;
    let mut metas: [(DrumPadMeta, std::ops::Range<usize>); PAD_COUNT] =
        std::array::from_fn(|_| (DrumPadMeta::default(), 0..0));
    let mut total_frames = 0usize;
    for (meta, pcm_range) in metas.iter_mut().take(pad_count.min(PAD_COUNT)) {
        let name_len = usize::from(reader.u8()?);
        if name_len > MAX_NAME_LEN {
            return None;
        }
        let name = String::from_utf8_lossy(reader.take(name_len)?).into_owned();
        let gain_db = reader.f32()?;
        let pan = reader.f32()?;
        let pitch_semitones = reader.f32()?;
        let start_frac = reader.f32()?;
        let end_frac = reader.f32()?;
        let decay_secs = reader.f32()?;
        let flags = reader.u8()?;
        let choke_group = reader.u8()?;
        let sample_rate = reader.u32()?;
        let frame_count = reader.u32()? as usize;
        if frame_count > MAX_PAD_FRAMES
            || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
        {
            return None;
        }
        let pcm_start = reader.pos;
        reader.take(frame_count.checked_mul(8)?)?;
        *pcm_range = pcm_start..reader.pos;
        total_frames += frame_count;
        *meta = DrumPadMeta {
            name,
            gain_db: if gain_db.is_finite() { gain_db } else { 0.0 },
            pan: if pan.is_finite() { pan } else { 0.0 },
            pitch_semitones: if pitch_semitones.is_finite() {
                pitch_semitones
            } else {
                0.0
            },
            start_frac: if start_frac.is_finite() {
                start_frac
            } else {
                0.0
            },
            end_frac: if end_frac.is_finite() { end_frac } else { 1.0 },
            decay_secs: if decay_secs.is_finite() {
                decay_secs
            } else {
                0.0
            },
            one_shot: flags & 0x01 != 0,
            reverse: flags & 0x02 != 0,
            muted: flags & 0x04 != 0,
            solo: flags & 0x08 != 0,
            choke_group: choke_group.min(4),
            sample_rate,
            frame_count: frame_count as u32,
        };
    }
    Some(metas)
}

/// Parses every pad's metadata, skipping PCM without copying it.
#[must_use]
pub fn parse_pad_metas(state_blob: &[u8]) -> [DrumPadMeta; PAD_COUNT] {
    let Some(extra) = extra_section(state_blob) else {
        return std::array::from_fn(|_| DrumPadMeta::default());
    };
    parse_pad_metas_extra(extra).unwrap_or_else(|| std::array::from_fn(|_| DrumPadMeta::default()))
}

fn default_param_state() -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + PARAMS.len() * 12);
    out.extend_from_slice(b"ODP1");
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&spec.default.to_le_bytes());
    }
    out
}

fn pack_rack(params: &[u8], pads: &[PadData; PAD_COUNT]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(DRUM_RACK_MAGIC);
    payload.extend_from_slice(&DRUM_RACK_VERSION.to_le_bytes());
    payload.push(PAD_COUNT as u8);
    payload.push(0);
    for pad in pads {
        let name = pad.meta.name.as_bytes();
        let name = &name[..name.len().min(MAX_NAME_LEN)];
        payload.push(name.len() as u8);
        payload.extend_from_slice(name);
        payload.extend_from_slice(&pad.meta.gain_db.to_le_bytes());
        payload.extend_from_slice(&pad.meta.pan.to_le_bytes());
        payload.extend_from_slice(&pad.meta.pitch_semitones.to_le_bytes());
        payload.extend_from_slice(&pad.meta.start_frac.to_le_bytes());
        payload.extend_from_slice(&pad.meta.end_frac.to_le_bytes());
        payload.extend_from_slice(&pad.meta.decay_secs.to_le_bytes());
        let mut flags = 0_u8;
        flags |= u8::from(pad.meta.one_shot);
        flags |= u8::from(pad.meta.reverse) << 1;
        flags |= u8::from(pad.meta.muted) << 2;
        flags |= u8::from(pad.meta.solo) << 3;
        payload.push(flags);
        payload.push(pad.meta.choke_group.min(4));
        payload.extend_from_slice(&pad.meta.sample_rate.to_le_bytes());
        let frames = pad.meta.frame_count as usize;
        payload.extend_from_slice(&(frames as u32).to_le_bytes());
        for index in 0..frames * 2 {
            payload.extend_from_slice(&pad.pcm.get(index).copied().unwrap_or(0.0).to_le_bytes());
        }
    }
    let mut out = if params.starts_with(b"ODP1") {
        params.to_vec()
    } else {
        default_param_state()
    };
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn replace_pad(
    existing_state: &[u8],
    pad_index: usize,
    meta: DrumPadMeta,
    new_pcm: Option<Vec<f32>>,
) -> Vec<u8> {
    if pad_index >= PAD_COUNT || meta.frame_count as usize > MAX_PAD_FRAMES {
        return existing_state.to_vec();
    }
    let extra = extra_section(existing_state);
    let mut pads = extra
        .and_then(parse_rack)
        .unwrap_or_else(|| std::array::from_fn(|_| PadData::default()));
    let existing_frames: usize = pads
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != pad_index)
        .map(|(_, pad)| pad.meta.frame_count as usize)
        .sum();
    let frames = new_pcm
        .as_ref()
        .map_or(pads[pad_index].meta.frame_count as usize, |pcm| {
            pcm.len() / 2
        });
    if existing_frames.saturating_add(frames) > MAX_RACK_TOTAL_FRAMES {
        return existing_state.to_vec();
    }
    let mut meta = meta;
    meta.frame_count = u32::try_from(frames).unwrap_or(0);
    pads[pad_index].meta = meta;
    if let Some(pcm) = new_pcm {
        pads[pad_index].pcm = pcm;
    } else {
        pads[pad_index].pcm.resize(frames.saturating_mul(2), 0.0);
    }
    let params = if existing_state.starts_with(b"ODP1") {
        let count = existing_state
            .get(4..8)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
            .unwrap_or(0) as usize;
        let end = 8 + count * 12;
        existing_state.get(..end).unwrap_or(existing_state)
    } else {
        &[]
    };
    pack_rack(params, &pads)
}

/// Updates one pad's metadata and optionally its PCM, preserving every other
/// pad and the `ODP1` parameter section.
#[must_use]
pub fn update_pad_in_state(
    existing_state: &[u8],
    pad_index: usize,
    meta: &DrumPadMeta,
    new_pcm: Option<(u32, &[f32], &[f32])>,
) -> Vec<u8> {
    let mut meta = meta.clone();
    let pcm = new_pcm.map(|(sample_rate, left, right)| {
        let frames = left.len().min(right.len()).min(MAX_PAD_FRAMES);
        meta.sample_rate = sample_rate;
        meta.frame_count = frames as u32;
        let mut pcm = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            pcm.push(if left[index].is_finite() {
                left[index]
            } else {
                0.0
            });
            pcm.push(if right[index].is_finite() {
                right[index]
            } else {
                0.0
            });
        }
        pcm
    });
    replace_pad(existing_state, pad_index, meta, pcm)
}

/// Removes one pad's sample.
#[must_use]
pub fn clear_pad_in_state(existing_state: &[u8], pad_index: usize) -> Vec<u8> {
    replace_pad(
        existing_state,
        pad_index,
        DrumPadMeta {
            one_shot: true,
            ..Default::default()
        },
        Some(Vec::new()),
    )
}

/// Min/max waveform envelope for one pad, `buckets` values across the sample.
///
/// Streams pad headers like [`parse_pad_metas_extra`]: other pads' PCM is
/// skipped by offset and only the target pad's bytes are scanned, so this
/// never materializes the rack's full stereo sample data.
#[must_use]
pub fn decode_pad_peaks(state_blob: &[u8], pad_index: usize, buckets: usize) -> Vec<(f32, f32)> {
    let buckets = buckets.clamp(1, 4096);
    let Some(extra) = extra_section(state_blob) else {
        return Vec::new();
    };
    let peaks = (|| {
        let mut reader = Reader::new(extra);
        if reader.take(4)? != DRUM_RACK_MAGIC {
            return None;
        }
        if reader.u16()? != DRUM_RACK_VERSION {
            return None;
        }
        let pad_count = usize::from(reader.u8()?);
        let _reserved = reader.u8()?;
        let mut total_frames = 0usize;
        for index in 0..pad_count.min(PAD_COUNT) {
            let name_len = usize::from(reader.u8()?);
            if name_len > MAX_NAME_LEN {
                return None;
            }
            reader.take(name_len)?;
            for _ in 0..6 {
                reader.f32()?;
            }
            let _flags = reader.u8()?;
            let _choke_group = reader.u8()?;
            let _sample_rate = reader.u32()?;
            let frame_count = reader.u32()? as usize;
            if frame_count > MAX_PAD_FRAMES
                || total_frames.saturating_add(frame_count) > MAX_RACK_TOTAL_FRAMES
            {
                return None;
            }
            let byte_len = frame_count.checked_mul(8)?;
            if index == pad_index {
                let pcm_bytes = reader.take(byte_len)?;
                if frame_count == 0 {
                    return Some(vec![(0.0, 0.0); buckets]);
                }
                let sample_at = |frame: usize, channel: usize| {
                    let offset = frame * 8 + channel * 4;
                    let bytes: [u8; 4] = pcm_bytes.get(offset..offset + 4)?.try_into().ok()?;
                    let value = f32::from_le_bytes(bytes);
                    Some(if value.is_finite() { value } else { 0.0 })
                };
                return Some(
                    (0..buckets)
                        .map(|bucket| {
                            let start = bucket * frame_count / buckets;
                            let end = ((bucket + 1) * frame_count / buckets)
                                .max(start + 1)
                                .min(frame_count);
                            let mut lo = 0.0_f32;
                            let mut hi = 0.0_f32;
                            for frame in start..end {
                                let left = sample_at(frame, 0).unwrap_or(0.0);
                                let right = sample_at(frame, 1).unwrap_or(0.0);
                                let mono = 0.5 * (left + right);
                                lo = lo.min(mono);
                                hi = hi.max(mono);
                            }
                            (lo, hi)
                        })
                        .collect(),
                );
            }
            reader.take(byte_len)?;
            total_frames += frame_count;
        }
        None
    })();
    peaks.unwrap_or_default()
}

/// Bytes per pad in the live snapshot: gain, pan, pitch, start, end, decay
/// (f32 each), flags, choke group.
const LIVE_PAD_BYTES: usize = 26;
const _: () = assert!(LIVE_PAD_BYTES * PAD_COUNT <= LIVE_EXTRA_BYTES);

/// Encodes every pad's mix/playback settings for a restart-free update.
fn encode_live(metas: &[DrumPadMeta; PAD_COUNT], live: &mut [u8; LIVE_EXTRA_BYTES]) {
    for (meta, out) in metas
        .iter()
        .zip(live.as_chunks_mut::<LIVE_PAD_BYTES>().0.iter_mut())
    {
        let floats = [
            meta.gain_db,
            meta.pan,
            meta.pitch_semitones,
            meta.start_frac,
            meta.end_frac,
            meta.decay_secs,
        ];
        for (value, bytes) in floats.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        out[24] = u8::from(meta.one_shot)
            | u8::from(meta.reverse) << 1
            | u8::from(meta.muted) << 2
            | u8::from(meta.solo) << 3;
        out[25] = meta.choke_group.min(4);
    }
}

#[derive(Clone, Default)]
struct PadSlot {
    pcm: Vec<f32>,
    sample_rate: u32,
    gain: f32,
    pan: f32,
    pitch: f32,
    start_frame: usize,
    end_frame: usize,
    decay_secs: f32,
    one_shot: bool,
    reverse: bool,
    muted: bool,
    solo: bool,
    choke_group: u8,
}

impl PadSlot {
    fn from_data(pad: &PadData) -> Self {
        let frames = (pad.meta.frame_count as usize).min(pad.pcm.len() / 2);
        let (start, end) = Self::pad_frame_range(pad.meta.start_frac, pad.meta.end_frac, frames);
        Self {
            pcm: pad.pcm.clone(),
            sample_rate: pad.meta.sample_rate.max(1),
            gain: db_to_gain(pad.meta.gain_db.clamp(-24.0, 6.0)),
            pan: pad.meta.pan.clamp(-1.0, 1.0),
            pitch: pad.meta.pitch_semitones.clamp(-24.0, 24.0),
            start_frame: start,
            end_frame: end,
            decay_secs: pad.meta.decay_secs.clamp(0.0, 10.0),
            one_shot: pad.meta.one_shot,
            reverse: pad.meta.reverse,
            muted: pad.meta.muted,
            solo: pad.meta.solo,
            choke_group: pad.meta.choke_group.min(4),
        }
    }

    fn frames(&self) -> usize {
        self.pcm.len() / 2
    }

    /// Clamps a fraction pair to an in-bounds, non-empty `[start, end)` range.
    /// Empty PCM yields `(0, 0)`; every other pad keeps `start < end <= frames`.
    fn pad_frame_range(start_frac: f32, end_frac: f32, frames: usize) -> (usize, usize) {
        if frames == 0 {
            return (0, 0);
        }
        let start = ((start_frac.clamp(0.0, 1.0) * frames as f32) as usize).min(frames - 1);
        let end = ((end_frac.clamp(0.0, 1.0) * frames as f32) as usize)
            .max(start + 1)
            .min(frames);
        (start, end)
    }

    /// Applies one pad's live snapshot (no allocation; PCM untouched).
    fn apply_live(&mut self, bytes: &[u8; LIVE_PAD_BYTES]) {
        let f = |index: usize| {
            let value = f32::from_le_bytes([
                bytes[index * 4],
                bytes[index * 4 + 1],
                bytes[index * 4 + 2],
                bytes[index * 4 + 3],
            ]);
            if value.is_finite() { Some(value) } else { None }
        };
        let frames = self.frames();
        self.gain = db_to_gain(f(0).unwrap_or(0.0).clamp(-24.0, 6.0));
        self.pan = f(1).unwrap_or(0.0).clamp(-1.0, 1.0);
        self.pitch = f(2).unwrap_or(0.0).clamp(-24.0, 24.0);
        let (start, end) = Self::pad_frame_range(f(3).unwrap_or(0.0), f(4).unwrap_or(1.0), frames);
        self.start_frame = start;
        self.end_frame = end;
        self.decay_secs = f(5).unwrap_or(0.0).clamp(0.0, 10.0);
        let flags = bytes[24];
        self.one_shot = flags & 0x01 != 0;
        self.reverse = flags & 0x02 != 0;
        self.muted = flags & 0x04 != 0;
        self.solo = flags & 0x08 != 0;
        self.choke_group = bytes[25].min(4);
    }
}

#[derive(Clone, Copy)]
struct RackVoice {
    active: bool,
    pad: usize,
    pos: f64,
    vel: f32,
    env: f32,
    decay_coef: f32,
    release: bool,
    release_coef: f32,
    choking: bool,
    choke_gain: f32,
    choke_step: f32,
    fade_in: f32,
    fade_step: f32,
}

impl RackVoice {
    const fn idle() -> Self {
        Self {
            active: false,
            pad: 0,
            pos: 0.0,
            vel: 0.0,
            env: 0.0,
            decay_coef: 1.0,
            release: false,
            release_coef: 1.0,
            choking: false,
            choke_gain: 1.0,
            choke_step: 0.0,
            fade_in: 1.0,
            fade_step: 0.0,
        }
    }
}

fn hermite(pcm: &[f32], frame: f64, channel: usize, start: usize, end: usize) -> f32 {
    let get = |index: isize| -> f32 {
        if end <= start {
            return 0.0;
        }
        let clamped = index.clamp(start as isize, end as isize - 1);
        pcm.get(clamped as usize * 2 + channel)
            .copied()
            .unwrap_or(0.0)
    };
    let index = frame.floor() as isize;
    let frac = (frame - index as f64) as f32;
    let (y0, y1, y2, y3) = (get(index - 1), get(index), get(index + 1), get(index + 2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + y1
}

pub struct DrumRack {
    sample_rate: f32,
    pads: [PadSlot; PAD_COUNT],
    voices: [RackVoice; MAX_VOICES],
    filter_l: Svf,
    filter_r: Svf,
}

impl DrumRack {
    fn any_solo(&self) -> bool {
        self.pads.iter().any(|pad| pad.solo)
    }

    fn pad_audible(&self, pad: &PadSlot, any_solo: bool) -> bool {
        !pad.muted && (!any_solo || pad.solo)
    }

    /// Starts one voice, choking the pad's group and stealing the quietest
    /// voice when all are busy.
    fn start_voice(&mut self, pad_index: usize, velocity: f32) {
        let pad = &self.pads[pad_index];
        if pad.frames() == 0 {
            return;
        }
        if pad.choke_group > 0 {
            for voice in &mut self.voices {
                if voice.active
                    && voice.pad != pad_index
                    && self.pads[voice.pad].choke_group == pad.choke_group
                {
                    voice.choking = true;
                    voice.choke_gain = voice.choke_gain.min(1.0);
                }
            }
        }
        let target = self
            .voices
            .iter()
            .position(|voice| !voice.active)
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.env.total_cmp(&b.env))
                    .map(|(index, _)| index)
            });
        let Some(index) = target else {
            return;
        };
        let stolen = self.voices[index].active;
        let choke_step = 1.0 / (0.005 * self.sample_rate.max(1.0));
        let mut voice = RackVoice::idle();
        voice.active = true;
        voice.pad = pad_index;
        voice.vel = velocity.clamp(0.0, 1.0);
        voice.env = 1.0;
        voice.pos = if pad.reverse {
            pad.end_frame.saturating_sub(1) as f64
        } else {
            pad.start_frame as f64
        };
        voice.decay_coef = if pad.decay_secs > 0.0 {
            decay_coefficient(pad.decay_secs, self.sample_rate)
        } else {
            1.0
        };
        voice.release_coef = decay_coefficient(0.03, self.sample_rate);
        voice.choke_step = choke_step;
        if stolen {
            voice.fade_in = 0.0;
            voice.fade_step = 1.0 / (0.003 * self.sample_rate.max(1.0));
        }
        self.voices[index] = voice;
    }
}

impl Kernel for DrumRack {
    const INFO: PluginInfo = PluginInfo {
        id: crate::DRUM_RACK_ID,
        name: "OverDAW Drum Rack",
        description: "16-pad multi-sample drum rack with per-pad pitch, trim, decay and choke groups",
        features: &[INSTRUMENT, DRUM, DRUM_MACHINE, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            pads: std::array::from_fn(|_| PadSlot::default()),
            voices: [RackVoice::idle(); MAX_VOICES],
            filter_l: Svf::default(),
            filter_r: Svf::default(),
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            *voice = RackVoice::idle();
        }
        self.filter_l.reset();
        self.filter_r.reset();
    }

    fn load_extra(&mut self, data: &[u8]) {
        let Some(extra) = extra_section(data) else {
            return;
        };
        let Some(pads) = parse_rack(extra) else {
            return;
        };
        self.pads = pads.each_ref().map(PadSlot::from_data);
        self.reset();
    }

    fn live_extra_delta(old: &[u8], new: &[u8], live: &mut [u8; LIVE_EXTRA_BYTES]) -> bool {
        // Pad mix/playback edits only touch headers: when every pad keeps
        // identical PCM, apply them live instead of re-activating (which
        // would reload all PCM and cut every sounding voice).
        let (Some(old_extra), Some(new_extra)) = (extra_section(old), extra_section(new)) else {
            return false;
        };
        let (Some(old_pads), Some(new_pads)) =
            (parse_pad_layout(old_extra), parse_pad_layout(new_extra))
        else {
            return false;
        };
        let same_pcm = old_pads.iter().zip(&new_pads).all(|((a, ar), (b, br))| {
            a.sample_rate == b.sample_rate
                && a.frame_count == b.frame_count
                && old_extra[ar.clone()] == new_extra[br.clone()]
        });
        if !same_pcm {
            return false;
        }
        encode_live(&new_pads.map(|(meta, _)| meta), live);
        true
    }

    fn apply_live(&mut self, live: &[u8; LIVE_EXTRA_BYTES]) {
        for (pad, bytes) in self
            .pads
            .iter_mut()
            .zip(live.as_chunks::<LIVE_PAD_BYTES>().0)
        {
            pad.apply_live(bytes);
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        let Some(offset) = key.checked_sub(RACK_BASE_KEY) else {
            return;
        };
        let pad_index = usize::from(offset);
        if pad_index >= PAD_COUNT {
            return;
        }
        let any_solo = self.any_solo();
        if !self.pad_audible(&self.pads[pad_index], any_solo) {
            return;
        }
        self.start_voice(pad_index, velocity);
    }

    fn note_off(&mut self, key: u8) {
        let Some(offset) = key.checked_sub(RACK_BASE_KEY) else {
            return;
        };
        let pad_index = usize::from(offset);
        if pad_index >= PAD_COUNT || self.pads[pad_index].one_shot {
            return;
        }
        for voice in &mut self.voices {
            if voice.active && voice.pad == pad_index {
                voice.release = true;
            }
        }
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let drive = params.get(DRIVE).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let cutoff = params.get(CUTOFF).copied().unwrap_or(20_000.0);
        let resonance = params
            .get(RESONANCE)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 0.9);
        let master = db_to_gain(
            params
                .get(MASTER_LEVEL)
                .copied()
                .unwrap_or(0.0)
                .clamp(-24.0, 6.0),
        );
        let filter_on = cutoff < 19_900.0 || resonance > 0.01;
        if filter_on {
            self.filter_l
                .set(cutoff, 0.707 + resonance, self.sample_rate);
            self.filter_r
                .set(cutoff, 0.707 + resonance, self.sample_rate);
        }
        let any_solo = self.any_solo();
        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            let pad = &self.pads[voice.pad];
            if pad.muted || (any_solo && !pad.solo) {
                // Terminate the voice: skipping here would freeze it active
                // forever (pool slot + pad LED stuck on).
                *voice = RackVoice::idle();
                continue;
            }
            let pad_level = params
                .get(voice.pad)
                .copied()
                .unwrap_or(0.0)
                .clamp(-24.0, 6.0);
            let gain = pad.gain * db_to_gain(pad_level);
            let pan_norm = (pad.pan + 1.0) * 0.5;
            let angle = pan_norm * std::f32::consts::FRAC_PI_2;
            let pan_l = angle.cos();
            let pan_r = angle.sin();
            let step = (pad.pitch / 12.0).exp2() * (pad.sample_rate as f32 / self.sample_rate);
            let step = if pad.reverse {
                -step as f64
            } else {
                step as f64
            };
            let start = pad.start_frame;
            let end = pad.end_frame.min(pad.frames());
            if end <= start {
                voice.active = false;
                continue;
            }
            let mut local = 0usize;
            // Render into the shared bus sample by sample so the global
            // filter and drive see the summed rack.
            while local < frames {
                if voice.choking {
                    voice.choke_gain -= voice.choke_step;
                    if voice.choke_gain <= 0.0 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                let frame = voice.pos;
                if frame < start as f64 || frame >= end as f64 {
                    *voice = RackVoice::idle();
                    break;
                }
                let sample_l = hermite(&pad.pcm, frame, 0, start, end);
                let sample_r = hermite(&pad.pcm, frame, 1, start, end);
                let envelope = voice.env * voice.choke_gain * voice.fade_in * voice.vel;
                left[local] += sample_l * envelope * gain * pan_l;
                right[local] += sample_r * envelope * gain * pan_r;
                voice.pos += step;
                if voice.decay_coef < 1.0 {
                    voice.env *= voice.decay_coef;
                    if voice.env < 1e-4 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                if voice.release {
                    voice.env *= voice.release_coef;
                    if voice.env < 1e-4 {
                        *voice = RackVoice::idle();
                        break;
                    }
                }
                if voice.fade_in < 1.0 {
                    voice.fade_in = (voice.fade_in + voice.fade_step).min(1.0);
                }
                local += 1;
            }
        }
        for index in 0..frames {
            let (mut l, mut r) = (left[index], right[index]);
            if filter_on {
                l = self.filter_l.process(l).low;
                r = self.filter_r.process(r).low;
            }
            if drive > 0.0 {
                // Gain-compensated saturation, matching drums.rs: pre-gain
                // into tanh, then normalize so unity stays roughly unity.
                let drive_gain = 1.0 + drive * 5.0;
                let norm = drive_gain.sqrt();
                l = (l * drive_gain).tanh() / norm;
                r = (r * drive_gain).tanh() / norm;
            }
            left[index] = l * master;
            right[index] = r * master;
        }
    }

    fn publish_meter(&self) -> u32 {
        let mut mask = 0_u32;
        for voice in &self.voices {
            if voice.active {
                mask |= 1 << voice.pad;
            }
        }
        (mask as f32).to_bits()
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;
    use crate::framework::Kernel;

    fn pad_meta(frames: u32, rate: u32) -> DrumPadMeta {
        DrumPadMeta {
            name: "Kick".to_owned(),
            sample_rate: rate,
            frame_count: frames,
            one_shot: true,
            ..Default::default()
        }
    }

    fn state_with_pad(frames: usize) -> Vec<u8> {
        let left = vec![0.5_f32; frames];
        let right = vec![0.25_f32; frames];
        update_pad_in_state(
            &[],
            0,
            &pad_meta(frames as u32, 48_000),
            Some((48_000, &left, &right)),
        )
    }

    #[test]
    fn pad_frame_range_never_exceeds_the_sample() {
        let empty = PadSlot::from_data(&PadData::default());
        assert_eq!((empty.start_frame, empty.end_frame), (0, 0));

        let data = PadData {
            meta: DrumPadMeta {
                frame_count: 64,
                start_frac: 1.0,
                end_frac: 1.0,
                ..Default::default()
            },
            pcm: vec![0.0; 128],
        };
        let slot = PadSlot::from_data(&data);
        assert_eq!(slot.frames(), 64);
        assert!(slot.start_frame < slot.frames());
        assert!(slot.end_frame <= slot.frames());

        let mut slot = PadSlot::from_data(&PadData {
            meta: DrumPadMeta {
                frame_count: 64,
                ..Default::default()
            },
            pcm: vec![0.0; 128],
        });
        let mut live = [0u8; LIVE_PAD_BYTES];
        live[12..16].copy_from_slice(&1.0_f32.to_le_bytes());
        live[16..20].copy_from_slice(&1.0_f32.to_le_bytes());
        slot.apply_live(&live);
        assert!(slot.start_frame < slot.frames());
        assert!(slot.end_frame <= slot.frames());
    }

    #[test]
    fn state_round_trip_preserves_all_pads_and_metadata() {
        let mut state = state_with_pad(128);
        let mut meta = parse_pad_metas(&state)[0].clone();
        meta.gain_db = -3.0;
        meta.pan = 0.4;
        meta.choke_group = 2;
        meta.name = "Snare".to_owned();
        state = update_pad_in_state(&state, 0, &meta, None);
        let metas = parse_pad_metas(&state);
        assert_eq!(metas[0].name, "Snare");
        assert_eq!(metas[0].choke_group, 2);
        assert!((metas[0].gain_db + 3.0).abs() < 1e-6);
        assert_eq!(metas[0].frame_count, 128);
        assert_eq!(metas[1], DrumPadMeta::default());
        let peaks = decode_pad_peaks(&state, 0, 8);
        assert_eq!(peaks.len(), 8);
        assert!(peaks.iter().any(|&(_, hi)| hi > 0.1));
    }

    #[test]
    fn clear_pad_removes_only_that_sample() {
        let state = state_with_pad(64);
        let cleared = clear_pad_in_state(&state, 0);
        assert_eq!(parse_pad_metas(&cleared)[0].frame_count, 0);
        assert!(
            decode_pad_peaks(&cleared, 0, 4)
                .iter()
                .all(|&(l, h)| l == 0.0 && h == 0.0)
        );
    }

    #[test]
    fn drum_rack_render_is_allocation_free_and_audible() {
        let state = state_with_pad(4_800);
        let mut rack = DrumRack::new(48_000.0, 512);
        rack.load_extra(&state);
        rack.note_on(RACK_BASE_KEY, 1.0);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        assert_no_alloc(|| {
            for _ in 0..8 {
                left.fill(0.0);
                right.fill(0.0);
                rack.render(&params, &mut left, &mut right);
            }
        });
        assert!(left.iter().any(|sample| sample.abs() > 0.01));
        assert!(rack.publish_meter() != 0);
    }

    #[test]
    fn choke_group_cuts_a_ringing_pad() {
        let frames = 48_000;
        let mut state = update_pad_in_state(
            &[],
            0,
            &DrumPadMeta {
                one_shot: true,
                decay_secs: 0.0,
                ..pad_meta(frames as u32, 48_000)
            },
            Some((48_000, &vec![0.5; frames], &vec![0.5; frames])),
        );
        state = update_pad_in_state(
            &state,
            1,
            &DrumPadMeta {
                one_shot: true,
                choke_group: 1,
                ..pad_meta(64, 48_000)
            },
            Some((48_000, &vec![0.5; 64], &vec![0.5; 64])),
        );
        // Give pad 0 the same group so it is the ringing voice.
        let mut meta0 = parse_pad_metas(&state)[0].clone();
        meta0.choke_group = 1;
        state = update_pad_in_state(&state, 0, &meta0, None);
        let mut rack = DrumRack::new(48_000.0, 512);
        rack.load_extra(&state);
        rack.note_on(RACK_BASE_KEY, 1.0);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let mut left = vec![0.0_f32; 2_048];
        let mut right = vec![0.0_f32; 2_048];
        rack.render(&params, &mut left, &mut right);
        rack.note_on(RACK_BASE_KEY + 1, 1.0);
        // Choke ramps over ~5 ms. Render ~21 ms (2 blocks), by which time
        // the 64-frame pad 1 has ended and pad 0's choke ramp must be done.
        for _ in 0..2 {
            left.fill(0.0);
            right.fill(0.0);
            rack.render(&params, &mut left, &mut right);
        }
        // One more block: the choked pad must be genuinely silent (an
        // unchoked 0.5-amplitude pad 0 would peak near 0.5 here) and its
        // meter bit must be clear, proving the voice actually stopped.
        left.fill(0.0);
        right.fill(0.0);
        rack.render(&params, &mut left, &mut right);
        let peak_after = left
            .iter()
            .chain(&right)
            .fold(0.0_f32, |peak, &s| peak.max(s.abs()));
        assert!(peak_after < 1e-4, "choked pad still audible: {peak_after}");
        assert_eq!(
            (f32::from_bits(rack.publish_meter()) as u32) & 1,
            0,
            "pad 0 voice still active after choke"
        );
    }
}
````

### FILE `crates/daw-plugins/src/sampler.rs` (845 lines, 31.6 KB)

````rust
//! OverDAW Sampler: a polyphonic chromatic sampler over a PCM payload.
//!
//! The sample itself travels in the plug-in's extra state section (see
//! [`pack_sample_state`]): hosts load it through the normal state mechanism,
//! the framework hands it to the kernel at activation, and `process` only
//! ever reads the pre-allocated buffer — zero allocation on the audio thread.

use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO};

use crate::dsp::{Svf, db_to_gain};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const ROOT_KEY: usize = 0;
const TUNE: usize = 1;
const START: usize = 2;
const END: usize = 3;
const LOOP: usize = 4;
const ONE_SHOT: usize = 5;
const ATTACK: usize = 6;
const DECAY: usize = 7;
const SUSTAIN: usize = 8;
const RELEASE: usize = 9;
const CUTOFF: usize = 10;
const RESONANCE: usize = 11;
const LEVEL: usize = 12;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Root Key", 0.0, 127.0, 60.0, Unit::Plain).stepped(),
    ParamSpec::new(1, "Tune", -100.0, 100.0, 0.0, Unit::Cents),
    ParamSpec::new(2, "Start", 0.0, 1.0, 0.0, Unit::Percent),
    ParamSpec::new(3, "End", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(4, "Loop", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(5, "One-Shot", 0.0, 1.0, 0.0, Unit::Percent).stepped(),
    ParamSpec::new(6, "Attack", 0.0, 1.0, 0.005, Unit::Seconds),
    ParamSpec::new(7, "Decay", 0.01, 2.0, 0.2, Unit::Seconds),
    ParamSpec::new(8, "Sustain", 0.0, 1.0, 0.8, Unit::Percent),
    ParamSpec::new(9, "Release", 0.01, 2.0, 0.25, Unit::Seconds),
    ParamSpec::new(10, "Filter Cutoff", 40.0, 20000.0, 18000.0, Unit::Hertz),
    ParamSpec::new(11, "Filter Res", 0.0, 0.9, 0.2, Unit::Plain),
    ParamSpec::new(12, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Magic prefix of a packed sample payload (inside the extra state section).
pub const SAMPLE_MAGIC: &[u8; 4] = b"ODS1";
/// Magic prefix of the optional slice table trailing the sample payload:
/// `ODSL` + base key (u8) + count (u8) + `(start_frame, end_frame)` u32 pairs.
pub const SLICE_MAGIC: &[u8; 4] = b"ODSL";
/// Upper bound on sample frames accepted from a state blob (~85 s at 48 kHz stereo).
/// The host enforces the same cap before packing so oversized files are
/// rejected with a clear error instead of silently falling back.
pub const MAX_SAMPLE_FRAMES: usize = 4_000_000;
const MAX_VOICES: usize = 12;

/// Packs decoded stereo PCM into the sampler's extra-state payload format:
/// magic, sample rate (u32 LE), frame count (u32 LE), interleaved f32 LE.
#[must_use]
pub fn pack_sample_state(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    let frames = left.len().min(right.len());
    let mut out = Vec::with_capacity(12 + frames * 8);
    out.extend_from_slice(SAMPLE_MAGIC);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(frames as u32).to_le_bytes());
    for index in 0..frames {
        out.extend_from_slice(&left[index].to_le_bytes());
        out.extend_from_slice(&right[index].to_le_bytes());
    }
    out
}

/// Packs a sample into a complete framework state blob (`ODP1` params plus
/// an `ODX1` extra section holding [`pack_sample_state`]). Parameter values
/// are preserved from `existing_state` when it is a valid `ODP1` blob
/// (unknown/garbage input falls back to spec defaults), so loading a sample
/// never resets the sampler's other settings. This is the form hosts must
/// store as the plug-in's `state_blob` — a bare `ODS1` payload is rejected
/// by the framework loader.
#[must_use]
pub fn pack_full_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
) -> Vec<u8> {
    let mut existing: Vec<(u32, f64)> = Vec::new();
    if existing_state.len() >= 8 && &existing_state[..4] == b"ODP1" {
        let count = u32::from_le_bytes(existing_state[4..8].try_into().unwrap_or([0; 4])).min(1024)
            as usize;
        for index in 0..count {
            let offset = 8 + index * 12;
            if offset + 12 > existing_state.len() {
                break;
            }
            let id = u32::from_le_bytes(
                existing_state[offset..offset + 4]
                    .try_into()
                    .unwrap_or([0; 4]),
            );
            let value = f64::from_le_bytes(
                existing_state[offset + 4..offset + 12]
                    .try_into()
                    .unwrap_or([0; 8]),
            );
            existing.push((id, value));
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"ODP1");
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        let value = existing
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map_or(spec.default, |(_, value)| *value);
        let value = if value.is_finite() {
            value.clamp(spec.min, spec.max)
        } else {
            spec.default
        };
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }
    let sample = pack_sample_state(sample_rate, left, right);
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(sample.len() as u32).to_le_bytes());
    out.extend_from_slice(&sample);
    out
}

/// Like [`pack_full_state`], plus an `ODSL` slice table appended after the
/// sample payload (still inside the extra section): triggering key
/// `base_key + i` plays slice `i` at unity pitch; other keys fall back to
/// chromatic playback. At most 255 slices are stored.
#[must_use]
pub fn pack_sliced_sampler_state(
    existing_state: &[u8],
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
    base_key: u8,
    slices: &[(u32, u32)],
) -> Vec<u8> {
    let mut out = pack_full_state(existing_state, sample_rate, left, right);
    let count = slices.len().min(255);
    let mut table = Vec::with_capacity(6 + count * 8);
    table.extend_from_slice(SLICE_MAGIC);
    table.push(base_key);
    table.push(count as u8);
    for &(start, end) in &slices[..count] {
        table.extend_from_slice(&start.to_le_bytes());
        table.extend_from_slice(&end.to_le_bytes());
    }
    // The ODX1 length prefix must cover sample + table, or the framework
    // loader would truncate the table before the kernel ever sees it.
    let params_len = 8 + u32::from_le_bytes(out[4..8].try_into().unwrap_or([0; 4])) as usize * 12;
    let extra_len_at = params_len + 4;
    if out.get(params_len..params_len + 4) == Some(b"ODX1") && extra_len_at + 4 <= out.len() {
        let extra_len = u32::from_le_bytes(out[extra_len_at..extra_len_at + 4].try_into().unwrap());
        let new_len = extra_len + table.len() as u32;
        out[extra_len_at..extra_len_at + 4].copy_from_slice(&new_len.to_le_bytes());
        out.extend_from_slice(&table);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone)]
struct Voice {
    active: bool,
    key: u8,
    pos: f64,
    vel: f32,
    env: f32,
    stage: Stage,
    filter_l: Svf,
    filter_r: Svf,
    /// Slice region `(start_frame, end_frame)` when the triggering key maps
    /// into the loaded slice table; `None` = chromatic Start/End playback.
    slice: Option<(u32, u32)>,
    /// One-Shot latched at `note_on`: toggling the global parameter
    /// mid-note must not change this voice's release/loop behavior.
    one_shot: bool,
}

impl Voice {
    fn new() -> Self {
        Self {
            active: false,
            key: 0,
            pos: 0.0,
            vel: 0.0,
            env: 0.0,
            stage: Stage::Idle,
            filter_l: Svf::default(),
            filter_r: Svf::default(),
            slice: None,
            one_shot: false,
        }
    }
}

/// Warm synthesized fallback (a decaying electric-bass pluck) so the sampler
/// sounds musical before any file is loaded.
fn fallback_pcm(sample_rate: f32) -> (u32, Box<[f32]>) {
    let frames = (sample_rate as usize).max(1);
    let mut pcm = vec![0.0_f32; frames * 2];
    let root = 55.0_f32; // A1
    for frame in 0..frames {
        let t = frame as f32 / sample_rate;
        let decay = (-3.0 * t).exp();
        let mut value = 0.0_f32;
        for (harmonic, gain) in [(1.0_f32, 0.6_f32), (2.0, 0.3), (3.0, 0.15), (4.0, 0.06)] {
            value += gain * (2.0 * std::f32::consts::PI * root * harmonic * t).sin();
        }
        let sample = value * decay * 0.7;
        pcm[frame * 2] = sample;
        pcm[frame * 2 + 1] = sample;
    }
    (sample_rate as u32, pcm.into_boxed_slice())
}

pub struct Sampler {
    sample_rate: f32,
    pcm: Box<[f32]>,
    pcm_rate: u32,
    voices: [Voice; MAX_VOICES],
    bend_semitones: f32,
    /// Cached One-Shot parameter (kept current by `sync_params`/`render`)
    /// so `note_off` can ignore releases while one-shot is armed.
    one_shot: bool,
    /// Optional slice table from the extra-state trailing `ODSL` section:
    /// key `slice_base_key + i` plays slice `i` at unity pitch.
    slices: Vec<Option<(u32, u32)>>,
    slice_base_key: u8,
}

impl Sampler {
    /// Interleaved PCM frame count currently loaded.
    pub fn frame_count(&self) -> usize {
        self.pcm.len() / 2
    }

    fn hermite(
        pcm: &[f32],
        frame: usize,
        frac: f64,
        channel: usize,
        v_start: usize,
        v_end: usize,
    ) -> f32 {
        // Clamp every tap inside [v_start, v_end) so slice playback never
        // bleeds frames from the neighbouring slice.
        let get = |index: isize| -> f32 {
            if v_end <= v_start {
                return 0.0;
            }
            let clamped = index.clamp(v_start as isize, v_end as isize - 1);
            pcm.get(clamped as usize * 2 + channel)
                .copied()
                .unwrap_or(0.0)
        };
        let i = frame as isize;
        let (y0, y1, y2, y3) = (get(i - 1), get(i), get(i + 1), get(i + 2));
        let x = frac as f32;
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * x + c2) * x + c1) * x + c0
    }
}

impl Kernel for Sampler {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.sampler",
        name: "OverDAW Sampler",
        description: "Polyphonic sampler: load any WAV/FLAC/MP3/OGG and play it chromatically",
        features: &[INSTRUMENT, SAMPLER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let (pcm_rate, pcm) = fallback_pcm(sample_rate);
        Self {
            sample_rate,
            pcm,
            pcm_rate,
            voices: std::array::from_fn(|_| Voice::new()),
            bend_semitones: 0.0,
            one_shot: false,
            slices: Vec::new(),
            slice_base_key: 0,
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
            voice.stage = Stage::Idle;
            voice.env = 0.0;
            voice.slice = None;
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
        self.bend_semitones = 0.0;
    }

    fn load_extra(&mut self, data: &[u8]) {
        if data.len() < 12 || &data[..4] != SAMPLE_MAGIC {
            return;
        }
        let rate = u32::from_le_bytes(data[4..8].try_into().unwrap()).max(1);
        let frames = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        if frames == 0 || frames > MAX_SAMPLE_FRAMES {
            return;
        }
        let needed = 12 + frames * 8;
        if data.len() < needed {
            return;
        }
        let mut pcm = vec![0.0_f32; frames * 2];
        for (chunk, out) in data[12..needed]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pcm.iter_mut())
        {
            // Crafted/corrupt blobs must not poison voice filters forever.
            let value = f32::from_le_bytes(*chunk);
            *out = if value.is_finite() { value } else { 0.0 };
        }
        self.pcm = pcm.into_boxed_slice();
        self.pcm_rate = rate;
        // Optional trailing slice table after the ODS1 payload:
        // "ODSL" + base_key u8 + count u8 + (start_frame, end_frame) pairs.
        self.slices.clear();
        let tail = &data[needed..];
        if tail.len() >= 6 && &tail[..4] == b"ODSL" {
            self.slice_base_key = tail[4];
            let count = usize::from(tail[5]);
            for index in 0..count {
                let offset = 6 + index * 8;
                if offset + 8 > tail.len() {
                    break;
                }
                let start = u32::from_le_bytes(tail[offset..offset + 4].try_into().unwrap());
                let end = u32::from_le_bytes(tail[offset + 4..offset + 8].try_into().unwrap());
                // Clamp to the loaded audio. Invalid/empty entries keep
                // their index as `None` so later slices stay on their
                // own keys instead of shifting down in pitch.
                let clamped_end = end.min(frames as u32);
                if (start as usize) < frames && clamped_end > start {
                    self.slices.push(Some((start, clamped_end)));
                } else {
                    self.slices.push(None);
                }
            }
        }
        self.reset();
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        let key = key.min(127);
        // Retrigger a voice already on this key.
        let target = self
            .voices
            .iter()
            .position(|voice| voice.active && voice.key == key)
            .or_else(|| self.voices.iter().position(|voice| !voice.active))
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.env.total_cmp(&b.env))
                    .map(|(index, _)| index)
            });
        let slice = key
            .checked_sub(self.slice_base_key)
            .and_then(|idx| self.slices.get(usize::from(idx)).copied())
            .flatten();
        if let Some(index) = target {
            let voice = &mut self.voices[index];
            voice.active = true;
            voice.key = key;
            voice.slice = slice;
            // -1.0 = "not yet positioned": render() snaps to the Start frame
            // (Start is a render-time param the kernel does not see here).
            voice.pos = -1.0;
            voice.vel = velocity.clamp(0.0, 1.0);
            voice.env = 0.0;
            voice.stage = Stage::Attack;
            voice.one_shot = self.one_shot;
            voice.filter_l.reset();
            voice.filter_r.reset();
        }
    }

    fn sync_params(&mut self, params: &[f32]) {
        self.one_shot = params.get(ONE_SHOT).is_some_and(|value| *value >= 0.5);
    }

    fn choke(&mut self) {
        // Panic/choke always stops every voice, latched one-shot included.
        self.reset();
    }

    fn note_off(&mut self, key: u8) {
        // Voices latched one-shot at note-on ignore note-off entirely, so
        // releasing a short trigger during Attack still finishes the full
        // envelope. Toggling One-Shot mid-note does not affect them.
        for voice in &mut self.voices {
            if voice.active && !voice.one_shot && voice.key == key && voice.stage != Stage::Release
            {
                voice.stage = Stage::Release;
            }
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        self.bend_semitones = semitones.clamp(-12.0, 12.0);
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames_total = self.frame_count();
        if frames_total == 0 {
            return;
        }
        let root = params[ROOT_KEY].round().clamp(0.0, 127.0);
        let tune_semitones = params[TUNE] / 100.0;
        let start_frame = (params[START].clamp(0.0, 1.0) * frames_total as f32) as usize;
        let mut end_frame = (params[END].clamp(0.0, 1.0) * frames_total as f32) as usize;
        if end_frame <= start_frame {
            end_frame = (start_frame + 1).min(frames_total);
        }
        let looping = params[LOOP] >= 0.5;
        let one_shot = params[ONE_SHOT] >= 0.5;
        self.one_shot = one_shot;
        let attack = params[ATTACK].max(0.0);
        let decay = params[DECAY].max(0.001);
        let sustain_level = params[SUSTAIN].clamp(0.0, 1.0);
        let release = params[RELEASE].max(0.001);
        let cutoff = params[CUTOFF];
        let resonance = params[RESONANCE];
        let level = db_to_gain(params[LEVEL]);
        let dt = 1.0 / self.sample_rate.max(1.0);
        let rate_ratio =
            f64::from(self.pcm_rate.max(1)) / f64::from(self.sample_rate.max(1.0) as u32);

        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            voice
                .filter_l
                .set(cutoff, 0.707 + resonance, self.sample_rate);
            voice
                .filter_r
                .set(cutoff, 0.707 + resonance, self.sample_rate);
        }

        for frame in 0..left.len().min(right.len()) {
            let mut mix_l = 0.0_f32;
            let mut mix_r = 0.0_f32;
            for voice in &mut self.voices {
                if !voice.active {
                    continue;
                }
                // Envelope.
                match voice.stage {
                    Stage::Attack => {
                        voice.env += dt / attack.max(0.0001);
                        if voice.env >= 1.0 {
                            voice.env = 1.0;
                            voice.stage = Stage::Decay;
                        }
                    }
                    Stage::Decay => {
                        voice.env += (sustain_level - voice.env) * (dt / decay).min(1.0);
                        if (voice.env - sustain_level).abs() < 0.001 {
                            voice.stage = Stage::Sustain;
                        }
                    }
                    Stage::Sustain => {}
                    Stage::Release => {
                        // Per-voice latch: a voice released while one-shot
                        // was off stays released even if the parameter was
                        // toggled on mid-release (never revived to Sustain).
                        if voice.one_shot {
                            voice.stage = Stage::Sustain;
                        } else {
                            voice.env -= dt / release;
                            if voice.env <= 0.0 {
                                voice.env = 0.0;
                                voice.active = false;
                                voice.stage = Stage::Idle;
                                continue;
                            }
                        }
                    }
                    Stage::Idle => {}
                }
                let semitones =
                    (f32::from(voice.key) - root) + tune_semitones + self.bend_semitones;
                // Sliced notes play their region at unity pitch; chromatic
                // notes use the global Start/End window and pitch ratio.
                let (v_start, v_end, ratio) = match voice.slice {
                    Some((s, e)) => (s as usize, e as usize, rate_ratio),
                    None => (
                        start_frame,
                        end_frame,
                        2.0_f64.powf(f64::from(semitones) / 12.0) * rate_ratio,
                    ),
                };
                if voice.pos < 0.0 {
                    voice.pos = v_start as f64;
                }
                let frame_index = voice.pos.floor() as usize;
                let frac = voice.pos - frame_index as f64;
                let raw_l = Self::hermite(&self.pcm, frame_index, frac, 0, v_start, v_end);
                let raw_r = Self::hermite(&self.pcm, frame_index, frac, 1, v_start, v_end);
                let env = voice.env * voice.vel * level;
                mix_l += voice.filter_l.process(raw_l).low * env.max(0.0);
                mix_r += voice.filter_r.process(raw_r).low * env.max(0.0);
                voice.pos += ratio;
                if voice.pos >= v_end as f64 {
                    if looping && !voice.one_shot && v_end > v_start {
                        let span = (v_end - v_start) as f64;
                        voice.pos = v_start as f64 + (voice.pos - v_start as f64) % span;
                    } else {
                        voice.active = false;
                        voice.stage = Stage::Idle;
                    }
                }
            }
            left[frame] += mix_l;
            right[frame] += mix_r;
        }
    }
}

#[cfg(test)]
mod tests {
    use assert_no_alloc::assert_no_alloc;

    use super::*;

    fn sine_pcm(frames: usize) -> (Vec<f32>, Vec<f32>) {
        let left: Vec<f32> = (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5)
            .collect();
        let right = left.clone();
        (left, right)
    }

    #[test]
    fn sampler_plays_chords_bends_loops_and_one_shots_without_allocating() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        let (left_data, right_data) = sine_pcm(48_000);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        let (mut left, mut right) = (vec![0.0_f32; 512], vec![0.0_f32; 512]);
        let mut chord_peak = 0.0_f32;
        assert_no_alloc(|| {
            for key in [60_u8, 64, 67] {
                sampler.note_on(key, 0.9);
            }
            sampler.pitch_bend(1.0);
            params[END] = 0.25; // first quarter of the sample
            for _ in 0..24 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
                chord_peak = chord_peak.max(
                    left.iter()
                        .chain(&right)
                        .fold(0.0_f32, |peak, s| peak.max(s.abs())),
                );
            }
        });
        let peak = chord_peak;
        assert!(peak > 0.05 && peak < 2.0, "chord peak {peak}");

        // Looping holds the region; notes release normally.
        params[LOOP] = 1.0;
        sampler.note_off(60);
        assert_no_alloc(|| {
            for _ in 0..8 {
                left.fill(0.0);
                right.fill(0.0);
                sampler.render(&params, &mut left, &mut right);
            }
        });
        // One-shot ignores note-off and plays to the region end, then stops.
        params[ONE_SHOT] = 1.0;
        params[LOOP] = 0.0;
        sampler.note_on(72, 0.9);
        sampler.note_off(72);
        for _ in 0..40 {
            left.fill(0.0);
            right.fill(0.0);
            sampler.render(&params, &mut left, &mut right);
        }
        let tail = left.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(tail < 1e-3, "one-shot voice never finished: {tail}");
    }

    #[test]
    fn slice_table_plays_each_region_at_unity_pitch() {
        // Regression test (audit #14 / test #3): ODSL slices play their own
        // regions at unity pitch under assert_no_alloc.
        let frames = 4_000usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                if i < 1_000 {
                    0.6
                } else if i < 2_000 {
                    -0.6
                } else {
                    0.9
                }
            })
            .collect();
        let right = left.clone();
        let packed = pack_sliced_sampler_state(
            &[],
            48_000,
            &left,
            &right,
            36,
            &[(0, 1_000), (1_000, 2_000)],
        );
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let render_key = |key: u8| -> Vec<f32> {
            let mut sampler = Sampler::new(48_000.0, 512);
            // The framework hands kernels only the ODX1 extra section.
            let param_count = u32::from_le_bytes(packed[4..8].try_into().unwrap()) as usize;
            let extra_at = 8 + param_count * 12;
            assert_eq!(&packed[extra_at..extra_at + 4], b"ODX1");
            let extra_len =
                u32::from_le_bytes(packed[extra_at + 4..extra_at + 8].try_into().unwrap()) as usize;
            let extra = &packed[extra_at + 8..extra_at + 8 + extra_len];
            sampler.load_extra(extra);
            assert_eq!(sampler.slices.len(), 2, "slice table must parse");
            assert_eq!(sampler.slice_base_key, 36);
            let mut out_l = vec![0.0_f32; 4_096];
            let mut out_r = vec![0.0_f32; 4_096];
            assert_no_alloc(|| {
                sampler.note_on(key, 1.0);
                for block in 0..8 {
                    sampler.render(
                        &params,
                        &mut out_l[block * 512..(block + 1) * 512],
                        &mut out_r[block * 512..(block + 1) * 512],
                    );
                }
            });
            out_l
        };
        let slice0 = render_key(36);
        assert!(
            slice0[400..900].iter().all(|s| *s > 0.25),
            "key 36 should play slice 0 (+0.6 region)"
        );
        assert!(
            slice0[2_500..].iter().all(|s| s.abs() < 0.05),
            "key 36 voice should end at its slice end"
        );
        let slice1 = render_key(37);
        assert!(
            slice1[400..900].iter().all(|s| *s < -0.25),
            "key 37 should play slice 1 (-0.6 region)"
        );
        // Outside the slice map: chromatic fallback plays through regions.
        let chromatic = render_key(60);
        assert!(
            chromatic.iter().take(2_500).any(|s| *s < -0.3),
            "key 60 should fall back to chromatic playback through slice 1's region"
        );
    }

    #[test]
    fn sample_state_round_trips_pcm_and_rate() {
        let (left_data, right_data) = sine_pcm(1_000);
        let packed = pack_sample_state(44_100, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        let fallback_frames = sampler.frame_count();
        sampler.load_extra(&packed);
        assert_eq!(sampler.frame_count(), 1_000);
        assert_eq!(sampler.pcm_rate, 44_100);
        assert_ne!(sampler.frame_count(), fallback_frames);
        assert_eq!(sampler.pcm[0], left_data[0]);
        assert_eq!(sampler.pcm[1], right_data[0]);
        // Garbage payloads are ignored.
        sampler.load_extra(b"garbage");
        assert_eq!(sampler.frame_count(), 1_000);
    }

    #[test]
    fn one_shot_released_during_attack_still_reaches_full_peak() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[ONE_SHOT] = 1.0;
        params[ATTACK] = 0.05; // 50 ms attack at 48 kHz = 2400 frames
        let (left_data, right_data) = sine_pcm(4_800);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        sampler.sync_params(&params);
        sampler.note_on(60, 1.0);
        sampler.note_off(60); // released during Attack: must be ignored

        let mut left = vec![0.0_f32; 512];
        let mut right = vec![0.0_f32; 512];
        let mut peak_env = 0.0_f32;
        for _ in 0..8 {
            left.fill(0.0);
            right.fill(0.0);
            sampler.render(&params, &mut left, &mut right);
            peak_env = peak_env.max(sampler.voices[0].env);
        }
        assert!(
            peak_env >= 0.99,
            "attack completed despite early release, env peak {peak_env}"
        );
    }

    #[test]
    fn toggling_one_shot_mid_note_does_not_block_release_and_choke_stops_one_shot() {
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[ONE_SHOT] = 0.0;
        let (left_data, right_data) = sine_pcm(4_800);
        let packed = pack_sample_state(48_000, &left_data, &right_data);
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        sampler.sync_params(&params);
        sampler.note_on(60, 1.0);
        assert!(!sampler.voices[0].one_shot, "latched off at note-on");

        // Toggle One-Shot on mid-note: the latched voice still releases.
        params[ONE_SHOT] = 1.0;
        sampler.sync_params(&params);
        sampler.note_off(60);
        assert_eq!(
            sampler.voices[0].stage,
            Stage::Release,
            "mid-note toggle must not trap the voice in Sustain"
        );

        // A fresh note-on latches the new setting; choke stops it anyway.
        sampler.note_on(60, 1.0);
        assert!(sampler.voices[0].one_shot, "latched on at the new note-on");
        sampler.choke();
        assert!(
            sampler.voices.iter().all(|v| !v.active),
            "choke silences one-shot voices"
        );
    }

    #[test]
    fn load_extra_clamps_slice_ends_to_loaded_frames() {
        let frames = 1_000_u32;
        let (left_data, right_data) = sine_pcm(frames as usize);
        let mut packed = pack_sample_state(48_000, &left_data, &right_data);
        packed.extend_from_slice(b"ODSL");
        packed.push(36); // slice base key
        packed.push(3); // slice count
        for (start, end) in [(0_u32, frames + 999), (frames + 10, frames + 20), (500, 5)] {
            packed.extend_from_slice(&start.to_le_bytes());
            packed.extend_from_slice(&end.to_le_bytes());
        }
        let mut sampler = Sampler::new(48_000.0, 512);
        sampler.load_extra(&packed);
        assert_eq!(
            sampler.slices,
            vec![Some((0, frames)), None, None],
            "end clamps to frames; out-of-range/empty slices keep their index as None"
        );
    }
    #[test]
    fn slice_playback_does_not_bleed_adjacent_spike() {
        // Slice 0 is constant 0.1; frame 1000 (first frame of slice 1) is
        // a full-scale spike. Hermite taps near the slice end must clamp
        // inside the slice instead of ringing the spike into slice 0.
        let frames = 2_000usize;
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                if i == 1_000 {
                    1.0
                } else if i < 1_000 {
                    0.1
                } else {
                    0.0
                }
            })
            .collect();
        let right = left.clone();
        let packed = pack_sliced_sampler_state(
            &[],
            22_050,
            &left,
            &right,
            36,
            &[(0, 1_000), (1_000, 2_000)],
        );
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let mut sampler = Sampler::new(48_000.0, 512);
        let param_count = u32::from_le_bytes(packed[4..8].try_into().unwrap()) as usize;
        let extra_at = 8 + param_count * 12;
        let extra_len =
            u32::from_le_bytes(packed[extra_at + 4..extra_at + 8].try_into().unwrap()) as usize;
        let extra = &packed[extra_at + 8..extra_at + 8 + extra_len];
        sampler.load_extra(extra);
        let mut out_l = vec![0.0_f32; 3_072];
        let mut out_r = vec![0.0_f32; 3_072];
        sampler.note_on(36, 1.0);
        for block in 0..6 {
            sampler.render(
                &params,
                &mut out_l[block * 512..(block + 1) * 512],
                &mut out_r[block * 512..(block + 1) * 512],
            );
        }
        let peak = out_l
            .iter()
            .chain(&out_r)
            .fold(0.0_f32, |peak, &s| peak.max(s.abs()));
        assert!(
            out_l[400..900].iter().any(|s| *s > 0.05),
            "slice 0 actually played"
        );
        assert!(
            peak < 0.25,
            "adjacent spike bled into slice 0 playback: peak {peak}"
        );
    }
}
````

### FILE `crates/daw-plugins/src/gm_player.rs` (661 lines, 21.1 KB)

````rust
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO, SYNTHESIZER};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};

use crate::dsp::{Smoothed, db_to_gain};
use crate::framework::{Kernel, PITCH_BEND_RANGE, ParamSpec, PluginInfo, Unit};

pub const GM_PLAYER_ID: &str = "org.overdaw.gm-player";
pub const SOUNDFONT_MAGIC: &[u8; 4] = b"ODSF";

const PROGRAM: usize = 0;
const DRUM_MODE: usize = 1;
const BANK: usize = 2;
const REVERB: usize = 3;
const CHORUS: usize = 4;
const LEVEL: usize = 5;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Program", 0.0, 127.0, 0.0, Unit::GmProgram).stepped(),
    ParamSpec::new(1, "Drum Kit", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(2, "Bank", 0.0, 127.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(3, "Reverb", 0.0, 1.0, 0.25, Unit::Percent),
    ParamSpec::new(4, "Chorus", 0.0, 1.0, 0.12, Unit::Percent),
    ParamSpec::new(5, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

pub const GM_PROGRAM_NAMES: [&str; 128] = [
    "Acoustic Grand Piano",
    "Bright Acoustic Piano",
    "Electric Grand Piano",
    "Honky-tonk Piano",
    "Electric Piano 1 (Rhodes)",
    "Electric Piano 2 (DX)",
    "Harpsichord",
    "Clavinet",
    "Celesta",
    "Glockenspiel",
    "Music Box",
    "Vibraphone",
    "Marimba",
    "Xylophone",
    "Tubular Bells",
    "Dulcimer",
    "Drawbar Organ",
    "Percussive Organ",
    "Rock Organ",
    "Church Organ",
    "Reed Organ",
    "Accordion",
    "Harmonica",
    "Tango Accordion",
    "Acoustic Guitar (nylon)",
    "Acoustic Guitar (steel)",
    "Electric Guitar (jazz)",
    "Electric Guitar (clean)",
    "Electric Guitar (muted)",
    "Overdriven Guitar",
    "Distortion Guitar",
    "Guitar Harmonics",
    "Acoustic Bass",
    "Electric Bass (finger)",
    "Electric Bass (pick)",
    "Fretless Bass",
    "Slap Bass 1",
    "Slap Bass 2",
    "Synth Bass 1",
    "Synth Bass 2",
    "Violin",
    "Viola",
    "Cello",
    "Contrabass",
    "Tremolo Strings",
    "Pizzicato Strings",
    "Orchestral Harp",
    "Timpani",
    "String Ensemble 1",
    "String Ensemble 2",
    "Synth Strings 1",
    "Synth Strings 2",
    "Choir Aahs",
    "Voice Oohs",
    "Synth Voice",
    "Orchestra Hit",
    "Trumpet",
    "Trombone",
    "Tuba",
    "Muted Trumpet",
    "French Horn",
    "Brass Section",
    "Synth Brass 1",
    "Synth Brass 2",
    "Soprano Sax",
    "Alto Sax",
    "Tenor Sax",
    "Baritone Sax",
    "Oboe",
    "English Horn",
    "Bassoon",
    "Clarinet",
    "Piccolo",
    "Flute",
    "Recorder",
    "Pan Flute",
    "Blown Bottle",
    "Shakuhachi",
    "Whistle",
    "Ocarina",
    "Lead 1 (square)",
    "Lead 2 (sawtooth)",
    "Lead 3 (calliope)",
    "Lead 4 (chiff)",
    "Lead 5 (charang)",
    "Lead 6 (voice)",
    "Lead 7 (fifths)",
    "Lead 8 (bass + lead)",
    "Pad 1 (new age)",
    "Pad 2 (warm)",
    "Pad 3 (polysynth)",
    "Pad 4 (choir)",
    "Pad 5 (bowed)",
    "Pad 6 (metallic)",
    "Pad 7 (halo)",
    "Pad 8 (sweep)",
    "FX 1 (rain)",
    "FX 2 (soundtrack)",
    "FX 3 (crystal)",
    "FX 4 (atmosphere)",
    "FX 5 (brightness)",
    "FX 6 (goblins)",
    "FX 7 (echoes)",
    "FX 8 (sci-fi)",
    "Sitar",
    "Banjo",
    "Shamisen",
    "Koto",
    "Kalimba",
    "Bagpipe",
    "Fiddle",
    "Shanai",
    "Tinkle Bell",
    "Agogo",
    "Steel Drums",
    "Woodblock",
    "Taiko Drum",
    "Melodic Tom",
    "Synth Drum",
    "Reverse Cymbal",
    "Guitar Fret Noise",
    "Breath Noise",
    "Seashore",
    "Bird Tweet",
    "Telephone Ring",
    "Helicopter",
    "Applause",
    "Gunshot",
];

/// Packs a SoundFont path reference into an `ODP1` + `ODX1(ODSF)` state blob.
/// Never embeds the `.sf2` audio bytes, keeping project files small.
#[must_use]
pub fn pack_gm_state(
    sf2_path: &str,
    program: u8,
    drum_mode: bool,
    bank: u8,
    reverb: f64,
    chorus: f64,
    level_db: f64,
) -> Vec<u8> {
    let overrides = [
        (0_u32, f64::from(program.min(127))),
        (1, if drum_mode { 1.0 } else { 0.0 }),
        (2, f64::from(bank.min(127))),
        (3, reverb.clamp(0.0, 1.0)),
        (4, chorus.clamp(0.0, 1.0)),
        (5, level_db.clamp(-24.0, 6.0)),
    ];
    let mut out = crate::framework::STATE_MAGIC.to_vec();
    out.extend_from_slice(&(PARAMS.len() as u32).to_le_bytes());
    for spec in PARAMS {
        let val = overrides
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map_or(spec.default, |&(_, v)| v);
        out.extend_from_slice(&spec.id.to_le_bytes());
        out.extend_from_slice(&val.clamp(spec.min, spec.max).to_le_bytes());
    }
    let path_bytes = sf2_path.as_bytes();
    let extra_len = 4 + 4 + path_bytes.len();
    out.extend_from_slice(b"ODX1");
    out.extend_from_slice(&(extra_len as u32).to_le_bytes());
    out.extend_from_slice(SOUNDFONT_MAGIC);
    out.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(path_bytes);
    out
}

pub const DEFAULT_SOUNDFONT_FILE: &str = "MuseScore_General.sf2";

/// Cache directory shared with the audio-to-MIDI downloader in
/// `daw-engine`: both resolve `directories::ProjectDirs::from("org",
/// "overdaw", "OverDAW")` and append `audio-to-midi/models/soundfonts`.
/// `daw-plugins` cannot depend on `daw-engine`, so the same resolution is
/// repeated here (and cross-checked by an engine-side test).
fn soundfont_cache_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("org", "overdaw", "OverDAW") {
        return dirs
            .cache_dir()
            .join("audio-to-midi")
            .join("models")
            .join("soundfonts");
    }
    std::env::temp_dir()
        .join("overdaw-audio-to-midi-cache")
        .join("models")
        .join("soundfonts")
}

/// Primary and legacy SoundFont cache locations, deduplicated.
#[must_use]
pub fn soundfont_cache_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![soundfont_cache_dir()];
    // Legacy pre-alignment location (Linux/macOS XDG-style path). Keep
    // searching it so existing downloads are still found.
    if let Some(base) = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
    {
        dirs.push(
            base.join("overdaw")
                .join("audio-to-midi")
                .join("soundfonts"),
        );
        dirs.push(
            base.join("overdaw")
                .join("OverDAW")
                .join("audio-to-midi")
                .join("models")
                .join("soundfonts"),
        );
    }
    dirs.dedup();
    dirs
}

/// Checks the env override, the OverDAW download cache, and common OS
/// SoundFont locations without touching the network. This is the one
/// discovery helper for both manual GM Player inserts (here, in
/// `daw-plugins`) and the audio-to-MIDI import (which delegates to it).
#[must_use]
pub fn find_available_soundfont() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("OVERDAW_SOUNDFONT_PATH") {
        let candidate = PathBuf::from(path.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for dir in soundfont_cache_dirs() {
        let cached = dir.join(DEFAULT_SOUNDFONT_FILE);
        if cached.is_file() && std::fs::metadata(&cached).map_or(0, |m| m.len()) > 1024 {
            return Some(cached);
        }
    }
    let system_candidates = [
        "/usr/share/sounds/sf2/MuseScore_General.sf2",
        "/usr/share/soundfonts/MuseScore_General.sf2",
        "/usr/share/sounds/sf2/FluidR3_GM.sf2",
        "/usr/share/soundfonts/FluidR3_GM.sf2",
        "/usr/share/sounds/sf2/GeneralUser_GS.sf2",
        "/usr/share/soundfonts/GeneralUser_GS.sf2",
        "/usr/share/sounds/sf2/default-GM.sf2",
    ];
    system_candidates
        .iter()
        .map(Path::new)
        .find(|candidate| candidate.is_file())
        .map(Path::to_path_buf)
}

/// The SoundFont path stored in a GM Player state blob, if any. Parses
/// the framework `ODP1` + `ODX1(ODSF)` layout without decoding audio.
#[must_use]
pub fn gm_soundfont_path(state: &[u8]) -> Option<String> {
    if state.len() < 8 || &state[..4] != crate::framework::STATE_MAGIC.as_slice() {
        return None;
    }
    let count = u32::from_le_bytes(state[4..8].try_into().ok()?) as usize;
    let rest = state.get(8usize.checked_add(count.checked_mul(12)?)?..)?;
    let (len_bytes, payload) = rest.split_first_chunk::<8>()?;
    if &len_bytes[..4] != b"ODX1" {
        return None;
    }
    let len = u32::from_le_bytes(len_bytes[4..8].try_into().ok()?) as usize;
    parse_soundfont_path(payload.get(..len)?)
}

/// Current `(program, drum_mode, bank, reverb, chorus, level_db)` from a
/// GM Player state blob, falling back to parameter defaults per missing
/// entry. Lets a SoundFont swap preserve every other setting.
#[must_use]
pub fn gm_state_params(state: &[u8]) -> (u8, bool, u8, f64, f64, f64) {
    let mut values = [0.0_f64; 6];
    for (index, spec) in PARAMS.iter().enumerate() {
        values[index] = spec.default;
    }
    if state.len() >= 8 && &state[..4] == crate::framework::STATE_MAGIC.as_slice() {
        let count = u32::from_le_bytes(state[4..8].try_into().unwrap_or_default()) as usize;
        let mut pos = 8;
        for _ in 0..count {
            let Some(id_bytes) = state.get(pos..pos + 4) else {
                break;
            };
            let id = u32::from_le_bytes(id_bytes.try_into().unwrap_or_default());
            let Some(value_bytes) = state.get(pos + 4..pos + 12) else {
                break;
            };
            let value = f64::from_le_bytes(value_bytes.try_into().unwrap_or_default());
            if let Some(index) = PARAMS.iter().position(|spec| spec.id == id) {
                values[index] = value;
            }
            pos += 12;
        }
    }
    (
        values[PROGRAM].round().clamp(0.0, 127.0) as u8,
        values[DRUM_MODE] >= 0.5,
        values[BANK].round().clamp(0.0, 127.0) as u8,
        values[REVERB],
        values[CHORUS],
        values[LEVEL],
    )
}

#[must_use]
pub fn parse_soundfont_path(extra: &[u8]) -> Option<String> {
    let rest = extra.strip_prefix(SOUNDFONT_MAGIC.as_slice())?;
    let (len_bytes, tail) = rest.split_first_chunk::<4>()?;
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len == 0 || len > 32 * 1024 {
        return None;
    }
    let slice = tail.get(..len)?;
    std::str::from_utf8(slice).ok().map(ToOwned::to_owned)
}

/// Loaded SoundFonts, weakly held: dropping the last GM Player instance
/// lets the (possibly ~100 MB) font be freed instead of pinning up to four
/// forever.
static SOUNDFONT_CACHE: OnceLock<Mutex<HashMap<PathBuf, Weak<SoundFont>>>> = OnceLock::new();

/// Inserts a weak handle, pruning dead entries and keeping at most four
/// live values. Generic so the ownership rule is testable without a binary
/// SoundFont fixture.
fn remember_weak<T>(cache: &mut HashMap<PathBuf, Weak<T>>, key: PathBuf, value: &Arc<T>) {
    cache.retain(|_, weak| weak.strong_count() > 0);
    if cache.len() >= 4 {
        cache.clear();
    }
    cache.insert(key, Arc::downgrade(value));
}

fn load_soundfont_cached(path: &Path) -> Option<Arc<SoundFont>> {
    let cache = SOUNDFONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = path.to_path_buf();
    if let Ok(guard) = cache.lock()
        && let Some(existing) = guard.get(&key).and_then(Weak::upgrade)
    {
        return Some(existing);
    }
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let sf = Arc::new(SoundFont::new(&mut reader).ok()?);
    if let Ok(mut guard) = cache.lock() {
        remember_weak(&mut guard, key, &sf);
    }
    Some(sf)
}

pub struct GmPlayer {
    sample_rate: f32,
    synth: Option<Synthesizer>,
    last_program: i32,
    last_bank: i32,
    last_drum_mode: bool,
    last_reverb_cc: i32,
    last_chorus_cc: i32,
    level: Smoothed,
}

impl GmPlayer {
    fn channel(&self) -> i32 {
        if self.last_drum_mode {
            Synthesizer::PERCUSSION_CHANNEL as i32
        } else {
            0
        }
    }

    fn apply_program_and_cc(&mut self, params: &[f32]) {
        let Some(synth) = &mut self.synth else {
            return;
        };
        let program = (params[PROGRAM].round() as i32).clamp(0, 127);
        let drum_mode = params[DRUM_MODE] >= 0.5;
        let bank = (params[BANK].round() as i32).clamp(0, 127);
        let reverb_cc = (params[REVERB].clamp(0.0, 1.0) * 127.0).round() as i32;
        let chorus_cc = (params[CHORUS].clamp(0.0, 1.0) * 127.0).round() as i32;

        if drum_mode != self.last_drum_mode {
            synth.note_off_all(true);
            self.last_drum_mode = drum_mode;
            self.last_program = -1;
            self.last_bank = -1;
            self.last_reverb_cc = -1;
            self.last_chorus_cc = -1;
        }
        let ch = if drum_mode {
            Synthesizer::PERCUSSION_CHANNEL as i32
        } else {
            0
        };
        if bank != self.last_bank && !drum_mode {
            synth.process_midi_message(ch, 0xB0, 0, bank);
            synth.process_midi_message(ch, 0xB0, 32, 0);
            self.last_bank = bank;
            self.last_program = -1;
        }
        if program != self.last_program {
            synth.process_midi_message(ch, 0xC0, program, 0);
            self.last_program = program;
        }
        if reverb_cc != self.last_reverb_cc {
            synth.process_midi_message(ch, 0xB0, 91, reverb_cc);
            self.last_reverb_cc = reverb_cc;
        }
        if chorus_cc != self.last_chorus_cc {
            synth.process_midi_message(ch, 0xB0, 93, chorus_cc);
            self.last_chorus_cc = chorus_cc;
        }
    }
}

impl Kernel for GmPlayer {
    const INFO: PluginInfo = PluginInfo {
        id: GM_PLAYER_ID,
        name: "OverDAW GM Player",
        description: "General MIDI SoundFont2 (.sf2) instrument player supporting all 128 GM programs and drum kits",
        features: &[INSTRUMENT, SAMPLER, SYNTHESIZER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate: sample_rate.max(1.0),
            synth: None,
            last_program: -1,
            last_bank: -1,
            last_drum_mode: false,
            last_reverb_cc: -1,
            last_chorus_cc: -1,
            level: Smoothed::new(0.015, sample_rate.max(1.0)),
        }
    }

    fn reset(&mut self) {
        if let Some(synth) = &mut self.synth {
            synth.note_off_all(true);
            synth.reset_all_controllers();
        }
        self.last_program = -1;
        self.last_bank = -1;
        self.last_reverb_cc = -1;
        self.last_chorus_cc = -1;
        self.level.reset();
    }

    fn load_extra(&mut self, data: &[u8]) {
        // A manually inserted GM Player (or a project whose stored path
        // moved) must not stay silent: fall back to any discovered
        // SoundFont before giving up.
        let owned_path;
        let path: &Path =
            match parse_soundfont_path(data).filter(|stored| Path::new(stored).is_file()) {
                Some(stored) => {
                    owned_path = PathBuf::from(stored);
                    &owned_path
                }
                None => match find_available_soundfont() {
                    Some(discovered) => {
                        owned_path = discovered;
                        &owned_path
                    }
                    None => {
                        self.synth = None;
                        return;
                    }
                },
            };
        let Some(sf) = load_soundfont_cached(path) else {
            self.synth = None;
            return;
        };
        let sr = (self.sample_rate.round() as i32).clamp(16_000, 192_000);
        let settings = SynthesizerSettings::new(sr);
        self.synth = Synthesizer::new(&sf, &settings).ok();
        self.last_program = -1;
        self.last_bank = -1;
        self.last_reverb_cc = -1;
        self.last_chorus_cc = -1;
    }

    fn sync_params(&mut self, params: &[f32]) {
        if params.len() >= PARAMS.len() {
            self.apply_program_and_cc(params);
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            let vel = (velocity.clamp(0.0, 1.0) * 127.0).round().clamp(1.0, 127.0) as i32;
            synth.note_on(ch, i32::from(key.min(127)), vel);
        }
    }

    fn note_off(&mut self, key: u8) {
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            synth.note_off(ch, i32::from(key.min(127)));
        }
    }

    fn handles_sustain(&self) -> bool {
        true
    }

    fn control_change(&mut self, cc: u8, value: u8) {
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            synth.process_midi_message(ch, 0xB0, i32::from(cc.min(127)), i32::from(value.min(127)));
        }
    }

    fn choke(&mut self) {
        if let Some(synth) = &mut self.synth {
            synth.note_off_all(true);
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            let norm = (semitones / PITCH_BEND_RANGE).clamp(-1.0, 1.0);
            let raw = (norm * 8_192.0 + 8_192.0).round().clamp(0.0, 16_383.0) as i32;
            synth.process_midi_message(ch, 0xE0, raw & 0x7F, (raw >> 7) & 0x7F);
        }
    }

    fn tail_frames(&self, _params: &[f32]) -> u32 {
        (2.0 * self.sample_rate).round() as u32
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        self.apply_program_and_cc(params);
        let Some(synth) = &mut self.synth else {
            left[..frames].fill(0.0);
            right[..frames].fill(0.0);
            return;
        };
        synth.render(&mut left[..frames], &mut right[..frames]);
        let target = db_to_gain(params[LEVEL].clamp(-24.0, 6.0));
        for (l, r) in left[..frames].iter_mut().zip(&mut right[..frames]) {
            let g = self.level.next(target);
            *l = if l.is_finite() {
                (*l * g).clamp(-8.0, 8.0)
            } else {
                0.0
            };
            *r = if r.is_finite() {
                (*r * g).clamp(-8.0, 8.0)
            } else {
                0.0
            };
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;

    #[test]
    fn gm_state_roundtrips_path_and_params() {
        let blob = pack_gm_state("/sounds/grand.sf2", 42, true, 3, 0.4, 0.2, -3.0);
        assert_eq!(
            gm_soundfont_path(&blob).as_deref(),
            Some("/sounds/grand.sf2")
        );
        let (program, drum_mode, bank, reverb, chorus, level) = gm_state_params(&blob);
        assert_eq!((program, drum_mode, bank), (42, true, 3));
        assert!((reverb - 0.4).abs() < 1e-9 && (chorus - 0.2).abs() < 1e-9);
        assert!((level + 3.0).abs() < 1e-9);
        assert_eq!(gm_soundfont_path(&[]), None);
        assert_eq!(gm_soundfont_path(&blob[..8]), None);
    }

    #[test]
    fn weak_soundfont_cache_releases_dropped_fonts() {
        // Audit #20d: the cache held strong references forever, pinning up to
        // ~860 MB of SoundFonts after the last player was dropped.
        let mut cache: HashMap<PathBuf, Weak<u32>> = HashMap::new();
        let key = PathBuf::from("MuseScore_General.sf2");
        let font = Arc::new(42_u32);
        remember_weak(&mut cache, key.clone(), &font);
        assert_eq!(cache[&key].upgrade().map(|value| *value), Some(42));
        drop(font);
        assert!(cache[&key].upgrade().is_none(), "font is freed on drop");
        // The next insertion prunes the dead entry.
        let next = Arc::new(7_u32);
        remember_weak(&mut cache, PathBuf::from("Other.sf2"), &next);
        assert!(!cache.contains_key(&key));
    }

    #[test]
    fn gm_player_renders_allocation_free_without_soundfont() {
        let mut player = GmPlayer::new(48_000.0, 256);
        let params = [0.0, 0.0, 0.0, 0.25, 0.12, 0.0];
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        assert_no_alloc(|| {
            player.note_on(60, 0.8);
            player.pitch_bend(1.0);
            player.render(&params, &mut l, &mut r);
            player.note_off(60);
        });
        assert!(l.iter().chain(&r).all(|s| s.is_finite()));
    }

    #[test]
    fn gm_state_roundtrips_soundfont_path_without_embedding_pcm() {
        let state = pack_gm_state("/tmp/MuseScore_General.sf2", 33, false, 0, 0.2, 0.1, -1.5);
        assert!(state.len() < 256, "state stays tiny: {} bytes", state.len());
        let extra_pos = state.windows(4).position(|w| w == b"ODX1").unwrap();
        let len =
            u32::from_le_bytes(state[extra_pos + 4..extra_pos + 8].try_into().unwrap()) as usize;
        let parsed = parse_soundfont_path(&state[extra_pos + 8..extra_pos + 8 + len]);
        assert_eq!(parsed.as_deref(), Some("/tmp/MuseScore_General.sf2"));
    }
}
````

### FILE `crates/daw-plugins/src/keys.rs` (235 lines, 7.9 KB)

````rust
//! OverDAW FM Keys: an eight-voice, two-operator FM synth tuned for electric pianos and bells.

use std::f32::consts::TAU;

use clack_plugin::plugin::features::{INSTRUMENT, STEREO, SYNTHESIZER};

use crate::dsp::{Smoothed, db_to_gain, decay_coefficient, midi_to_hz};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const RATIO: usize = 0;
const BRIGHTNESS: usize = 1;
const MOD_DECAY: usize = 2;
const ATTACK: usize = 3;
const DECAY: usize = 4;
const SUSTAIN: usize = 5;
const RELEASE: usize = 6;
const VELOCITY: usize = 7;
const DETUNE: usize = 8;
const LEVEL: usize = 9;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Ratio", 1.0, 8.0, 1.0, Unit::Multiplier).stepped(),
    ParamSpec::new(1, "Brightness", 0.0, 1.0, 0.45, Unit::Percent),
    ParamSpec::new(2, "Tine Decay", 0.05, 4.0, 0.7, Unit::Seconds),
    ParamSpec::new(3, "Attack", 1.0, 2000.0, 2.0, Unit::Milliseconds),
    ParamSpec::new(4, "Decay", 0.05, 8.0, 1.8, Unit::Seconds),
    ParamSpec::new(5, "Sustain", 0.0, 1.0, 0.3, Unit::Percent),
    ParamSpec::new(6, "Release", 5.0, 5000.0, 380.0, Unit::Milliseconds),
    ParamSpec::new(7, "Velocity", 0.0, 1.0, 0.7, Unit::Percent),
    ParamSpec::new(8, "Detune", 0.0, 25.0, 5.0, Unit::Cents),
    ParamSpec::new(9, "Level", -24.0, 6.0, -4.0, Unit::Decibels),
];

const VOICES: usize = 32;
const MAX_INDEX: f32 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Release,
}

#[derive(Clone, Copy)]
struct Voice {
    key: u8,
    stage: Stage,
    age: u64,
    velocity: f32,
    freq: f32,
    env: f32,
    tine: f32,
    phase_mod: f32,
    phase_l: f32,
    phase_r: f32,
}

impl Voice {
    const IDLE: Self = Self {
        key: 0,
        stage: Stage::Idle,
        age: 0,
        velocity: 0.0,
        freq: 0.0,
        env: 0.0,
        tine: 0.0,
        phase_mod: 0.0,
        phase_l: 0.0,
        phase_r: 0.0,
    };
}

pub struct FmKeys {
    sample_rate: f32,
    voices: [Voice; VOICES],
    clock: u64,
    bend: f32,
    bend_smooth: Smoothed,
    level_smooth: Smoothed,
}

impl FmKeys {
    fn pick_voice(&self, key: u8) -> usize {
        if let Some(index) = self
            .voices
            .iter()
            .position(|v| v.stage != Stage::Idle && v.key == key)
        {
            return index;
        }
        if let Some(index) = self.voices.iter().position(|v| v.stage == Stage::Idle) {
            return index;
        }
        // Steal the quietest released voice, or failing that the oldest held one.
        let released = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.stage == Stage::Release)
            .min_by(|a, b| a.1.env.total_cmp(&b.1.env))
            .map(|(index, _)| index);
        released.unwrap_or_else(|| {
            self.voices
                .iter()
                .enumerate()
                .min_by_key(|(_, v)| v.age)
                .map_or(0, |(index, _)| index)
        })
    }
}

impl Kernel for FmKeys {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.fm-keys",
        name: "OverDAW FM Keys",
        description: "Eight-voice FM electric piano and bell synth",
        features: &[INSTRUMENT, SYNTHESIZER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            voices: [Voice::IDLE; VOICES],
            clock: 0,
            bend: 0.0,
            bend_smooth: Smoothed::new(0.01, sample_rate),
            level_smooth: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.voices = [Voice::IDLE; VOICES];
        self.bend = 0.0;
        self.bend_smooth.reset();
        self.level_smooth.reset();
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        let index = self.pick_voice(key);
        self.clock += 1;
        let previous = self.voices[index];
        let retrigger = previous.stage != Stage::Idle && previous.key == key;
        self.voices[index] = Voice {
            key,
            stage: Stage::Attack,
            age: self.clock,
            velocity: velocity.clamp(0.0, 1.0),
            freq: midi_to_hz(f32::from(key)),
            // Keep the current level on retrigger so repeated notes don't click.
            env: if retrigger { previous.env } else { 0.0 },
            tine: 1.0,
            phase_mod: if retrigger { previous.phase_mod } else { 0.0 },
            phase_l: if retrigger { previous.phase_l } else { 0.0 },
            phase_r: if retrigger { previous.phase_r } else { 0.25 },
        };
    }

    fn note_off(&mut self, key: u8) {
        for voice in self
            .voices
            .iter_mut()
            .filter(|v| v.key == key && matches!(v.stage, Stage::Attack | Stage::Decay))
        {
            voice.stage = Stage::Release;
        }
    }

    fn pitch_bend(&mut self, semitones: f32) {
        self.bend = semitones;
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let sr = self.sample_rate;
        let ratio = params[RATIO].round().max(1.0);
        let brightness = params[BRIGHTNESS];
        let attack_step = 1.0 / (params[ATTACK] * 0.001 * sr).max(1.0);
        let decay_coef = decay_coefficient(params[DECAY], sr);
        let sustain = params[SUSTAIN];
        let release_coef = decay_coefficient(params[RELEASE] * 0.001, sr);
        let tine_coef = decay_coefficient(params[MOD_DECAY], sr);
        let sensitivity = params[VELOCITY];
        let detune = 2.0_f32.powf(params[DETUNE] / 2400.0);
        let level_target = db_to_gain(params[LEVEL]) * 0.3;

        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let bend = 2.0_f32.powf(self.bend_smooth.next(self.bend) / 12.0);
            let level = self.level_smooth.next(level_target);
            let (mut sum_l, mut sum_r) = (0.0, 0.0);
            for voice in self.voices.iter_mut().filter(|v| v.stage != Stage::Idle) {
                match voice.stage {
                    Stage::Attack => {
                        voice.env += attack_step;
                        if voice.env >= 1.0 {
                            voice.env = 1.0;
                            voice.stage = Stage::Decay;
                        }
                    }
                    Stage::Decay => voice.env = sustain + (voice.env - sustain) * decay_coef,
                    Stage::Release => {
                        voice.env *= release_coef;
                        if voice.env < 1e-4 {
                            voice.stage = Stage::Idle;
                            continue;
                        }
                    }
                    Stage::Idle => {}
                }
                let velocity_gain = 1.0 - sensitivity + sensitivity * voice.velocity;
                // Harder hits and higher brightness drive the modulator further ("bark").
                let index = brightness
                    * MAX_INDEX
                    * (0.35 + 0.65 * voice.velocity)
                    * (0.15 + 0.85 * voice.tine);
                voice.tine *= tine_coef;

                let freq = voice.freq * bend / sr;
                voice.phase_mod = (voice.phase_mod + freq * ratio).fract();
                voice.phase_l = (voice.phase_l + freq * detune).fract();
                voice.phase_r = (voice.phase_r + freq / detune).fract();
                let modulation = (voice.phase_mod * TAU).sin() * index;
                let gain = voice.env * velocity_gain;
                // Low notes lean left, high notes right, like sitting at a keyboard.
                let pan = ((f32::from(voice.key) - 64.0) / 64.0).clamp(-1.0, 1.0) * 0.25;
                sum_l += (voice.phase_l * TAU + modulation).sin() * gain * (1.0 - pan.max(0.0));
                sum_r += (voice.phase_r * TAU + modulation).sin() * gain * (1.0 + pan.min(0.0));
            }
            *l = (sum_l * level).tanh();
            *r = (sum_r * level).tanh();
        }
    }
}
````

### FILE `crates/daw-plugins/src/drums.rs` (439 lines, 16.0 KB)

````rust
//! OverDAW Drums: a fully synthesized drum machine laid out on the General MIDI drum map.

use clack_plugin::plugin::features::{DRUM, DRUM_MACHINE, INSTRUMENT, STEREO, SYNTHESIZER};

use crate::dsp::{Noise, Svf, db_to_gain, decay_coefficient, sine};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const KICK_TUNE: usize = 0;
const KICK_DECAY: usize = 1;
const SNARE_TONE: usize = 2;
const SNARE_DECAY: usize = 3;
const HAT_DECAY: usize = 4;
const TOM_TUNE: usize = 5;
const DRIVE: usize = 6;
const LEVEL: usize = 7;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Kick Tune", 35.0, 90.0, 50.0, Unit::Hertz),
    ParamSpec::new(1, "Kick Decay", 0.1, 1.5, 0.45, Unit::Seconds),
    ParamSpec::new(2, "Snare Snap", 0.0, 1.0, 0.55, Unit::Percent),
    ParamSpec::new(3, "Snare Decay", 0.05, 0.6, 0.2, Unit::Seconds),
    ParamSpec::new(4, "Open Hat Decay", 0.1, 1.5, 0.45, Unit::Seconds),
    ParamSpec::new(5, "Tom Tune", 0.5, 2.0, 1.0, Unit::Multiplier),
    ParamSpec::new(6, "Drive", 0.0, 1.0, 0.15, Unit::Percent),
    ParamSpec::new(7, "Level", -24.0, 6.0, 0.0, Unit::Decibels),
];

/// Square-wave partials of an analog-style metallic cymbal (Hz).
const METAL: [f32; 6] = [205.3, 304.4, 369.6, 522.7, 540.0, 800.0];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    Kick,
    Snare,
    Clap,
    Rim,
    ClosedHat,
    OpenHat,
    TomLow,
    TomMid,
    TomHigh,
    Crash,
    Ride,
    Cowbell,
}

const PIECES: [Piece; 12] = [
    Piece::Kick,
    Piece::Snare,
    Piece::Clap,
    Piece::Rim,
    Piece::ClosedHat,
    Piece::OpenHat,
    Piece::TomLow,
    Piece::TomMid,
    Piece::TomHigh,
    Piece::Crash,
    Piece::Ride,
    Piece::Cowbell,
];

impl Piece {
    /// Maps a General MIDI drum key to a piece and its base pitch in Hz.
    fn for_key(key: u8) -> Option<(Self, f32)> {
        Some(match key {
            35 | 36 => (Self::Kick, 0.0),
            37 => (Self::Rim, 1700.0),
            38 | 40 => (Self::Snare, 185.0),
            39 => (Self::Clap, 1150.0),
            42 | 44 => (Self::ClosedHat, 1.0),
            46 => (Self::OpenHat, 1.0),
            41 => (Self::TomLow, 78.0),
            43 => (Self::TomLow, 96.0),
            45 => (Self::TomMid, 118.0),
            47 => (Self::TomMid, 140.0),
            48 => (Self::TomHigh, 165.0),
            50 => (Self::TomHigh, 195.0),
            49 | 52 | 55 | 57 => (Self::Crash, 1.0),
            51 | 53 | 59 => (Self::Ride, 1.3),
            56 => (Self::Cowbell, 1.0),
            _ => return None,
        })
    }

    fn index(self) -> usize {
        PIECES.iter().position(|&piece| piece == self).unwrap_or(0)
    }

    fn pan(self) -> f32 {
        match self {
            Self::ClosedHat | Self::OpenHat => 0.25,
            Self::TomLow => -0.35,
            Self::TomHigh => 0.35,
            Self::Crash => -0.3,
            Self::Ride => 0.3,
            Self::Cowbell => 0.15,
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy)]
struct Voice {
    piece: Piece,
    active: bool,
    elapsed: u32,
    level: f32,
    freq: f32,
    phases: [f32; 6],
    amp: f32,
    amp_coef: f32,
    noise_amp: f32,
    noise_coef: f32,
    pitch_env: f32,
    pitch_coef: f32,
    /// Smooth choke gain (1.0 until a closed hat chokes this voice, then an
    /// ~8 ms exponential decay instead of a hard cut).
    choke_gain: f32,
    choke_coef: f32,
    filter_a: Svf,
    filter_b: Svf,
}

impl Voice {
    fn idle(piece: Piece) -> Self {
        Self {
            piece,
            active: false,
            elapsed: 0,
            level: 0.0,
            freq: 0.0,
            phases: [0.0; 6],
            amp: 0.0,
            amp_coef: 0.0,
            noise_amp: 0.0,
            noise_coef: 0.0,
            pitch_env: 0.0,
            pitch_coef: 0.0,
            choke_gain: 1.0,
            choke_coef: 1.0,
            filter_a: Svf::default(),
            filter_b: Svf::default(),
        }
    }
}

pub struct Drums {
    sample_rate: f32,
    voices: [Voice; 12],
    noise: Noise,
    params: [f32; 8],
}

impl Drums {
    fn trigger(&mut self, piece: Piece, base: f32, velocity: f32) {
        let sr = self.sample_rate;
        let p = self.params;
        let mut voice = Voice::idle(piece);
        voice.active = true;
        voice.level = 0.2 + 0.8 * velocity.clamp(0.0, 1.0);
        voice.amp = 1.0;
        match piece {
            Piece::Kick => {
                voice.freq = p[KICK_TUNE];
                voice.amp_coef = decay_coefficient(p[KICK_DECAY], sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.09, sr);
                voice.noise_amp = 0.35;
                voice.noise_coef = decay_coefficient(0.006, sr);
            }
            Piece::Snare => {
                voice.freq = base;
                voice.amp_coef = decay_coefficient(0.14, sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.03, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = decay_coefficient(p[SNARE_DECAY], sr);
                voice.filter_a = Svf::new(1800.0, 0.6, sr);
            }
            Piece::Clap => {
                voice.amp_coef = decay_coefficient(0.004, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = decay_coefficient(0.22, sr);
                voice.filter_a = Svf::new(base, 1.6, sr);
            }
            Piece::Rim => {
                voice.freq = base;
                voice.amp_coef = decay_coefficient(0.035, sr);
                voice.noise_amp = 0.6;
                voice.noise_coef = decay_coefficient(0.012, sr);
                voice.filter_a = Svf::new(3000.0, 0.8, sr);
            }
            Piece::ClosedHat | Piece::OpenHat | Piece::Crash | Piece::Ride => {
                let decay = match piece {
                    Piece::ClosedHat => 0.07,
                    Piece::OpenHat => p[HAT_DECAY],
                    Piece::Crash => 1.8,
                    _ => 1.2,
                };
                voice.freq = base;
                voice.amp_coef = decay_coefficient(decay, sr);
                voice.noise_amp = 1.0;
                voice.noise_coef = voice.amp_coef;
                let (band, high) = match piece {
                    Piece::Crash => (7000.0, 4500.0),
                    Piece::Ride => (5200.0, 3500.0),
                    _ => (10_000.0, 7000.0),
                };
                voice.filter_a = Svf::new(band, 0.9, sr);
                voice.filter_b = Svf::new(high, 0.707, sr);
                if piece == Piece::ClosedHat {
                    // Smooth ~8 ms exponential choke of a ringing open hat
                    // (allocation-free; previously a hard cut that clicked).
                    let open = &mut self.voices[Piece::OpenHat.index()];
                    if open.active {
                        open.choke_coef = decay_coefficient(0.008, sr);
                    }
                }
            }
            Piece::TomLow | Piece::TomMid | Piece::TomHigh => {
                voice.freq = base * p[TOM_TUNE];
                let decay = if piece == Piece::TomLow { 0.55 } else { 0.4 };
                voice.amp_coef = decay_coefficient(decay, sr);
                voice.pitch_env = 1.0;
                voice.pitch_coef = decay_coefficient(0.12, sr);
                voice.noise_amp = 0.25;
                voice.noise_coef = decay_coefficient(0.01, sr);
            }
            Piece::Cowbell => {
                voice.amp_coef = decay_coefficient(0.35, sr);
                voice.filter_a = Svf::new(900.0, 2.5, sr);
            }
        }
        self.voices[piece.index()] = voice;
    }

    fn render_voice(voice: &mut Voice, noise: &mut Noise, p: &[f32; 8], sr: f32) -> f32 {
        let white = noise.sample();
        let out = match voice.piece {
            Piece::Kick => {
                let freq = voice.freq * (1.0 + 2.8 * voice.pitch_env * voice.pitch_env);
                voice.phases[0] = (voice.phases[0] + freq / sr).fract();
                sine(voice.phases[0]) * voice.amp + white * voice.noise_amp * 0.5
            }
            Piece::Snare => {
                let bend = 1.0 + 0.4 * voice.pitch_env;
                voice.phases[0] = (voice.phases[0] + voice.freq * bend / sr).fract();
                voice.phases[1] = (voice.phases[1] + voice.freq * 1.78 * bend / sr).fract();
                let body =
                    (sine(voice.phases[0]) * 0.65 + sine(voice.phases[1]) * 0.35) * voice.amp;
                let snap = voice.filter_a.process(white).high * voice.noise_amp;
                let mix = p[SNARE_TONE];
                body * (1.0 - mix) * 1.1 + snap * mix * 1.3
            }
            Piece::Clap => {
                let burst = (sr * 0.011) as u32;
                // Three quick hand claps, then a diffuse room tail.
                let env = if voice.elapsed < burst * 3 {
                    if voice.elapsed.is_multiple_of(burst) {
                        voice.amp = 1.0;
                    }
                    voice.amp
                } else {
                    voice.noise_amp * 0.7
                };
                voice.filter_a.process(white).band * env * 2.2
            }
            Piece::Rim => {
                voice.phases[0] = (voice.phases[0] + voice.freq / sr).fract();
                sine(voice.phases[0]) * voice.amp * 0.6
                    + voice.filter_a.process(white).high * voice.noise_amp
            }
            Piece::ClosedHat | Piece::OpenHat | Piece::Crash | Piece::Ride => {
                let mut metal = 0.0;
                for (phase, partial) in voice.phases.iter_mut().zip(METAL) {
                    *phase = (*phase + partial * 1.7 * voice.freq / sr).fract();
                    metal += if *phase < 0.5 { 1.0 } else { -1.0 };
                }
                let noise_share = if matches!(voice.piece, Piece::Crash) {
                    0.45
                } else {
                    0.25
                };
                let source = metal / 6.0 * (1.0 - noise_share) + white * noise_share;
                let band = voice.filter_a.process(source).band;
                voice.filter_b.process(band).high * voice.amp * 2.5
            }
            Piece::TomLow | Piece::TomMid | Piece::TomHigh => {
                let freq = voice.freq * (1.0 + 0.5 * voice.pitch_env);
                voice.phases[0] = (voice.phases[0] + freq / sr).fract();
                sine(voice.phases[0]) * voice.amp + white * voice.noise_amp * 0.4
            }
            Piece::Cowbell => {
                voice.phases[0] = (voice.phases[0] + 540.0 / sr).fract();
                voice.phases[1] = (voice.phases[1] + 800.0 / sr).fract();
                let square = |phase: f32| if phase < 0.5 { 1.0 } else { -1.0 };
                let tone = square(voice.phases[0]) + square(voice.phases[1]);
                // A fast initial drop gives the stick attack before the ring.
                let attack = if voice.elapsed < (sr * 0.02) as u32 {
                    1.6
                } else {
                    1.0
                };
                voice.filter_a.process(tone).band * voice.amp * attack * 0.9
            }
        };
        voice.amp *= voice.amp_coef;
        voice.noise_amp *= voice.noise_coef;
        voice.pitch_env *= voice.pitch_coef;
        voice.choke_gain *= voice.choke_coef;
        voice.elapsed = voice.elapsed.saturating_add(1);
        let clap_bursting = voice.piece == Piece::Clap && voice.elapsed < (sr * 0.033) as u32;
        let choked_out = voice.choke_coef < 1.0 && voice.choke_gain < 1e-4;
        if choked_out || (voice.amp < 1e-4 && voice.noise_amp < 1e-4 && !clap_bursting) {
            voice.active = false;
        }
        out * voice.choke_gain * voice.level
    }
}

impl Kernel for Drums {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.drums",
        name: "OverDAW Drums",
        description: "Synthesized drum machine on the General MIDI drum map (kick C2, snare D2, clap D#2, hats F#2/A#2)",
        features: &[INSTRUMENT, DRUM_MACHINE, DRUM, SYNTHESIZER, STEREO],
        instrument: true,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            voices: PIECES.map(Voice::idle),
            noise: Noise::new(0x0D0D_2024),
            params: std::array::from_fn(|index| PARAMS[index].default as f32),
        }
    }

    fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        if let Some((piece, base)) = Piece::for_key(key) {
            self.trigger(piece, base, velocity);
        }
    }

    fn sync_params(&mut self, params: &[f32]) {
        // Triggers read the cached copy, so keep it current before events
        // (e.g. a tick-0 hit right after a preset load).
        let count = params.len().min(PARAMS.len());
        self.params[..count].copy_from_slice(&params[..count]);
    }

    fn publish_meter(&self) -> u32 {
        // Bitmask of voices sounding right now (1 << piece index), for pad
        // flashes. Encoded as f32 bits like every other meter: the host
        // decodes with `f32::from_bits`, so a raw mask would read as ~0.
        let mask = self
            .voices
            .iter()
            .enumerate()
            .fold(0_u32, |mask, (idx, voice)| {
                if voice.active {
                    mask | (1 << idx)
                } else {
                    mask
                }
            });
        (mask as f32).to_bits()
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        self.params.copy_from_slice(&params[..PARAMS.len()]);
        let p = self.params;
        let drive = 1.0 + p[DRIVE] * 5.0;
        let level = db_to_gain(p[LEVEL]) * 0.8;
        let sr = self.sample_rate;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (mut sum_l, mut sum_r) = (0.0, 0.0);
            for voice in self.voices.iter_mut().filter(|voice| voice.active) {
                let pan = voice.piece.pan();
                let sample = Self::render_voice(voice, &mut self.noise, &p, sr);
                sum_l += sample * (1.0 - pan.max(0.0));
                sum_r += sample * (1.0 + pan.min(0.0));
            }
            *l = (sum_l * drive).tanh() / drive.sqrt() * level;
            *r = (sum_r * drive).tanh() / drive.sqrt() * level;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_hat_smoothly_chokes_open_hat() {
        let mut drums = Drums::new(48_000.0, 512);
        let params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        drums.note_on(46, 1.0); // open hat
        let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
        drums.render(&params, &mut left, &mut right);
        drums.note_on(42, 1.0); // closed hat chokes it
        let open = &drums.voices[Piece::OpenHat.index()];
        assert!(open.active, "choke is a fade, not a hard cut");
        assert!(open.choke_coef < 1.0, "choke decay engaged");
        // ~8 ms time constant: after 100 ms the choked voice is gone.
        for _ in 0..10 {
            drums.render(&params, &mut left, &mut right);
        }
        assert!(
            !drums.voices[Piece::OpenHat.index()].active,
            "choked open hat must stop within ~100 ms"
        );
    }

    #[test]
    fn tick_zero_hit_uses_synced_preset_params() {
        // A preset load followed by a hit at sample 0 (no preceding render)
        // must trigger with the preset's Kick Tune/Decay, not defaults.
        // `sync_params` is what the processor calls before the event loop.
        let mut drums = Drums::new(48_000.0, 512);
        let mut params: Vec<f32> = PARAMS.iter().map(|spec| spec.default as f32).collect();
        params[KICK_TUNE] = 42.0; // "Punchy 808"
        params[KICK_DECAY] = 0.9;
        drums.sync_params(&params);
        drums.note_on(36, 1.0);
        let kick = &drums.voices[0];
        assert!(kick.piece == Piece::Kick);
        assert_eq!(kick.freq, 42.0);
        assert_eq!(kick.amp_coef, decay_coefficient(0.9, 48_000.0));
    }
}
````

### FILE `crates/daw-plugins/src/chorus.rs` (113 lines, 4.1 KB)

````rust
//! OverDAW Chorus: a stereo modulated-delay chorus.

use std::f32::consts::{PI, TAU};

use clack_plugin::plugin::features::{AUDIO_EFFECT, CHORUS, STEREO};

use crate::dsp::Smoothed;
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const RATE: usize = 0;
const DEPTH: usize = 1;
const DELAY: usize = 2;
const SPREAD: usize = 3;
const FEEDBACK: usize = 4;
const MIX: usize = 5;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Rate", 0.05, 5.0, 0.6, Unit::Hertz),
    ParamSpec::new(1, "Depth", 0.0, 8.0, 2.5, Unit::Milliseconds),
    ParamSpec::new(2, "Delay", 4.0, 30.0, 11.0, Unit::Milliseconds),
    ParamSpec::new(3, "Width", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(4, "Feedback", 0.0, 0.7, 0.0, Unit::Percent),
    ParamSpec::new(5, "Mix", 0.0, 1.0, 0.5, Unit::Percent),
];

const MAX_DELAY_MS: f32 = 30.0 + 8.0 + 2.0;

pub struct Chorus {
    sample_rate: f32,
    buffer_l: Box<[f32]>,
    buffer_r: Box<[f32]>,
    write: usize,
    lfo: f32,
    delay: Smoothed,
    depth: Smoothed,
    mix: Smoothed,
}

fn read(buffer: &[f32], write: usize, delay_samples: f32) -> f32 {
    let len = buffer.len();
    let position = write as f32 + len as f32 - delay_samples;
    let base = position.floor();
    let frac = position - base;
    let a = buffer[base as usize % len];
    let b = buffer[(base as usize + 1) % len];
    a + (b - a) * frac
}

impl Kernel for Chorus {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.chorus",
        name: "OverDAW Chorus",
        description: "Stereo chorus with width and feedback",
        features: &[AUDIO_EFFECT, CHORUS, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let len = ((MAX_DELAY_MS * 0.001 * sample_rate) as usize + 4).next_power_of_two();
        Self {
            sample_rate,
            buffer_l: vec![0.0; len].into_boxed_slice(),
            buffer_r: vec![0.0; len].into_boxed_slice(),
            write: 0,
            lfo: 0.0,
            delay: Smoothed::new(0.05, sample_rate),
            depth: Smoothed::new(0.05, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.buffer_l.fill(0.0);
        self.buffer_r.fill(0.0);
        self.lfo = 0.0;
        self.delay.reset();
        self.depth.reset();
        self.mix.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let ms = self.sample_rate * 0.001;
        let rate = params[RATE] / self.sample_rate;
        let offset = params[SPREAD] * PI;
        let feedback = params[FEEDBACK];
        let len = self.buffer_l.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let base = self.delay.next(params[DELAY]) * ms;
            let depth = self.depth.next(params[DEPTH]) * ms;
            let mix = self.mix.next(params[MIX]);
            self.lfo = (self.lfo + rate).fract();
            let delay_l = base + depth * (0.5 + 0.5 * (self.lfo * TAU).sin());
            let delay_r = base + depth * (0.5 + 0.5 * (self.lfo * TAU + offset).sin());
            let wet_l = read(&self.buffer_l, self.write, delay_l.max(1.0));
            let wet_r = read(&self.buffer_r, self.write, delay_r.max(1.0));
            // Non-finite input must never enter the feedback delay line
            // (one NaN would poison the line until reset); writes are
            // clamped like the Delay kernel's.
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            self.buffer_l[self.write] = (dry_l + wet_l * feedback).clamp(-4.0, 4.0);
            self.buffer_r[self.write] = (dry_r + wet_r * feedback).clamp(-4.0, 4.0);
            self.write = (self.write + 1) % len;
            // Equal-power crossfade keeps loudness steady across the mix range.
            let dry = (mix * PI * 0.5).cos();
            let wet = (mix * PI * 0.5).sin();
            *l = dry_l * dry + wet_l * wet;
            *r = dry_r * dry + wet_r * wet;
        }
    }
}
````

### FILE `crates/daw-plugins/src/compressor.rs` (183 lines, 6.6 KB)

````rust
//! OverDAW Compressor: a stereo-linked feed-forward compressor with a soft knee.

use clack_plugin::plugin::features::{AUDIO_EFFECT, COMPRESSOR, MIXING, STEREO};

use crate::dsp::{Smoothed, db_to_gain, gain_to_db, smoothing_coefficient};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const THRESHOLD: usize = 0;
const RATIO: usize = 1;
const ATTACK: usize = 2;
const RELEASE: usize = 3;
const KNEE: usize = 4;
const MAKEUP: usize = 5;
const MIX: usize = 6;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Threshold", -60.0, 0.0, -18.0, Unit::Decibels),
    ParamSpec::new(1, "Ratio", 1.0, 20.0, 4.0, Unit::Ratio),
    ParamSpec::new(2, "Attack", 0.1, 100.0, 10.0, Unit::Milliseconds),
    ParamSpec::new(3, "Release", 10.0, 1000.0, 120.0, Unit::Milliseconds),
    ParamSpec::new(4, "Knee", 0.0, 12.0, 6.0, Unit::Decibels),
    ParamSpec::new(5, "Makeup", 0.0, 24.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Mix", 0.0, 1.0, 1.0, Unit::Percent),
];

pub struct Compressor {
    sample_rate: f32,
    /// Current gain reduction in dB (positive numbers reduce).
    reduction: f32,
    makeup: Smoothed,
    mix: Smoothed,
    /// Per-sample sidechain peak levels for the current span (empty = none).
    sidechain_peak: Box<[f32]>,
    sidechain_active: bool,
    /// Explicit host connection signal (see `Kernel::set_sidechain_connected`).
    sidechain_connected: bool,
}

/// Static gain curve: how many dB to reduce a signal at `level_db`.
pub fn gain_reduction(level_db: f32, threshold: f32, ratio: f32, knee: f32) -> f32 {
    let over = level_db - threshold;
    let slope = 1.0 - 1.0 / ratio.max(1.0);
    if knee > 0.0 && over.abs() <= knee * 0.5 {
        slope * (over + knee * 0.5).powi(2) / (2.0 * knee)
    } else if over > 0.0 {
        slope * over
    } else {
        0.0
    }
}

impl Compressor {
    /// The gain reduction the compressor is currently applying, in dB.
    pub fn reduction_db(&self) -> f32 {
        self.reduction
    }
}

impl Kernel for Compressor {
    fn publish_meter(&self) -> u32 {
        self.reduction_db().to_bits()
    }

    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.compressor",
        name: "OverDAW Compressor",
        description: "Stereo-linked compressor with soft knee, makeup gain and parallel mix",
        features: &[AUDIO_EFFECT, COMPRESSOR, MIXING, STEREO],
        instrument: false,
        has_sidechain: true,
        params: PARAMS,
    };

    fn new(sample_rate: f32, max_frames: usize) -> Self {
        Self {
            sample_rate,
            reduction: 0.0,
            makeup: Smoothed::new(0.02, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            sidechain_peak: vec![0.0; max_frames.max(1)].into_boxed_slice(),
            sidechain_active: false,
            sidechain_connected: false,
        }
    }

    fn reset(&mut self) {
        self.reduction = 0.0;
        self.makeup.reset();
        self.mix.reset();
        self.sidechain_peak.fill(0.0);
        self.sidechain_active = false;
        self.sidechain_connected = false;
    }

    fn set_sidechain_connected(&mut self, connected: bool) {
        self.sidechain_connected = connected;
    }

    fn set_sidechain(&mut self, left: &[f32], right: &[f32]) {
        let n = left.len().min(right.len()).min(self.sidechain_peak.len());
        if n == 0 {
            self.sidechain_active = false;
            return;
        }
        for index in 0..n {
            let peak = left[index].abs().max(right[index].abs());
            self.sidechain_peak[index] = if peak.is_finite() { peak } else { 0.0 };
        }
        self.sidechain_peak[n..].fill(0.0);
        // Connectedness is explicit (host constant-mask), never inferred
        // from level: a silent gap between kicks must release against the
        // sidechain detector, not fall back to self-compression.
        self.sidechain_active = self.sidechain_connected;
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let attack = smoothing_coefficient(params[ATTACK] * 0.001, self.sample_rate);
        let release = smoothing_coefficient(params[RELEASE] * 0.001, self.sample_rate);
        for (index, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            // Non-finite samples are silenced, never passed through.
            if !l.is_finite() {
                *l = 0.0;
            }
            if !r.is_finite() {
                *r = 0.0;
            }
            // A connected sidechain drives the detector instead
            // of the effect's own input (the input is never passed through).
            let detector = if self.sidechain_active {
                self.sidechain_peak[index.min(self.sidechain_peak.len() - 1)]
            } else {
                l.abs().max(r.abs())
            };
            let level = gain_to_db(detector);
            let target = gain_reduction(level, params[THRESHOLD], params[RATIO], params[KNEE]);
            let coefficient = if target > self.reduction {
                attack
            } else {
                release
            };
            self.reduction += (target - self.reduction) * coefficient;
            let mix = self.mix.next(params[MIX]);
            let gain = db_to_gain(self.makeup.next(params[MAKEUP]) - self.reduction);
            let wet = 1.0 - mix + mix * gain;
            *l *= wet;
            *r *= wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_silent_sidechain_releases_instead_of_self_compressing() {
        let params: Vec<f32> = PARAMS.iter().map(|s| s.default as f32).collect();
        let run = |connected: bool| {
            let mut comp = Compressor::new(48_000.0, 512);
            comp.set_sidechain_connected(connected);
            comp.set_sidechain(&[0.0; 512], &[0.0; 512]);
            let mut l = vec![0.5_f32; 48_000];
            let mut r = vec![0.5_f32; 48_000];
            comp.render(&params, &mut l, &mut r);
            l[24_000..].iter().map(|s| s * s).sum::<f32>() / 24_000.0
        };
        let released = run(true);
        let self_compressed = run(false);
        assert!(
            released > self_compressed * 1.2,
            "connected silent sidechain should release: {released} vs {self_compressed}"
        );
    }

    #[test]
    fn gain_curve_matches_ratio_above_the_knee() {
        assert_eq!(gain_reduction(-30.0, -18.0, 4.0, 6.0), 0.0);
        assert!((gain_reduction(-6.0, -18.0, 4.0, 6.0) - 9.0).abs() < 1e-4);
        let at_threshold = gain_reduction(-18.0, -18.0, 4.0, 6.0);
        assert!(at_threshold > 0.0 && at_threshold < 1.0);
        assert_eq!(gain_reduction(0.0, -18.0, 1.0, 0.0), 0.0);
    }
}
````

### FILE `crates/daw-plugins/src/delay.rs` (154 lines, 5.4 KB)

````rust
//! OverDAW Delay: a stereo echo with ping-pong, a darkening feedback filter, and mix.

use clack_plugin::plugin::features::{AUDIO_EFFECT, DELAY, STEREO};

use crate::dsp::{Smoothed, Svf};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const TIME: usize = 0;
const FEEDBACK: usize = 1;
const PING_PONG: usize = 2;
const TONE: usize = 3;
const MIX: usize = 4;

pub(crate) const MIX_ID: u32 = 4;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Time", 10.0, 2000.0, 375.0, Unit::Milliseconds),
    ParamSpec::new(1, "Feedback", 0.0, 0.95, 0.35, Unit::Percent),
    ParamSpec::new(2, "Ping-pong", 0.0, 1.0, 0.5, Unit::Percent),
    ParamSpec::new(3, "Tone", 500.0, 20_000.0, 6000.0, Unit::Hertz),
    ParamSpec::new(MIX_ID, "Mix", 0.0, 1.0, 0.25, Unit::Percent),
];

const MAX_SECONDS: f32 = 2.05;
/// Longest tail any built-in reports, in seconds.
pub(crate) const MAX_TAIL_SECONDS: f64 = 30.0;

/// Frames until an echo loop of `loop_frames` with gain `feedback` per pass
/// decays to -60 dB (amplitude 0.001), capped at [`MAX_TAIL_SECONDS`].
pub(crate) fn tail_from_feedback(
    loop_frames: f64,
    feedback: f64,
    mix: f64,
    sample_rate: f64,
) -> u32 {
    let cap = (MAX_TAIL_SECONDS * sample_rate.max(0.0)).min(f64::from(u32::MAX));
    if mix.is_nan() || mix <= 0.0 || loop_frames.is_nan() || loop_frames <= 0.0 {
        return 0;
    }
    let frames = if feedback.is_nan() || feedback <= 0.0 {
        loop_frames
    } else if feedback < 0.999 {
        let repeats = (-3.0_f64 / feedback.log10()).ceil().max(1.0);
        loop_frames * repeats
    } else {
        cap
    };
    frames.ceil().clamp(0.0, cap) as u32
}

pub struct Delay {
    sample_rate: f32,
    buffer_l: Box<[f32]>,
    buffer_r: Box<[f32]>,
    write: usize,
    time: Smoothed,
    mix: Smoothed,
    tone_l: Svf,
    tone_r: Svf,
    tone_hz: f32,
}

fn read(buffer: &[f32], write: usize, delay: f32) -> f32 {
    let len = buffer.len();
    let position = write as f32 + len as f32 - delay;
    let base = position.floor();
    let frac = position - base;
    let a = buffer[base as usize % len];
    let b = buffer[(base as usize + 1) % len];
    a + (b - a) * frac
}

impl Kernel for Delay {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.delay",
        name: "OverDAW Delay",
        description: "Stereo echo with ping-pong and a darkening feedback filter",
        features: &[AUDIO_EFFECT, DELAY, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let len = (MAX_SECONDS * sample_rate) as usize + 4;
        Self {
            sample_rate,
            buffer_l: vec![0.0; len].into_boxed_slice(),
            buffer_r: vec![0.0; len].into_boxed_slice(),
            write: 0,
            // Slow enough that sweeping the time gives a tape-like pitch glide, not clicks.
            time: Smoothed::new(0.08, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            tone_l: Svf::new(6000.0, 0.707, sample_rate),
            tone_r: Svf::new(6000.0, 0.707, sample_rate),
            tone_hz: 6000.0,
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        let delay_frames = f64::from(params[TIME]) * 0.001 * f64::from(self.sample_rate);
        tail_from_feedback(
            delay_frames,
            f64::from(params[FEEDBACK]),
            f64::from(params[MIX]),
            f64::from(self.sample_rate),
        )
    }

    fn reset(&mut self) {
        self.buffer_l.fill(0.0);
        self.buffer_r.fill(0.0);
        self.time.reset();
        self.mix.reset();
        self.tone_l.reset();
        self.tone_r.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        if (params[TONE] - self.tone_hz).abs() > 1.0 {
            self.tone_hz = params[TONE];
            self.tone_l.set(self.tone_hz, 0.707, self.sample_rate);
            self.tone_r.set(self.tone_hz, 0.707, self.sample_rate);
        }
        let feedback = params[FEEDBACK];
        let cross = params[PING_PONG];
        let len = self.buffer_l.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let delay = (self.time.next(params[TIME]) * 0.001 * self.sample_rate)
                .clamp(1.0, len as f32 - 2.0);
            let echo_l = read(&self.buffer_l, self.write, delay);
            let echo_r = read(&self.buffer_r, self.write, delay);
            // Ping-pong feeds each side's echo into the other side.
            let back_l = self
                .tone_l
                .process(echo_l * (1.0 - cross) + echo_r * cross)
                .low;
            let back_r = self
                .tone_r
                .process(echo_r * (1.0 - cross) + echo_l * cross)
                .low;
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            let input_l = dry_l * (1.0 - cross * 0.5) + dry_r * cross * 0.5;
            let input_r = dry_r * (1.0 - cross);
            self.buffer_l[self.write] = (input_l + back_l * feedback).clamp(-4.0, 4.0);
            self.buffer_r[self.write] = (input_r + back_r * feedback).clamp(-4.0, 4.0);
            self.write = (self.write + 1) % len;
            let mix = self.mix.next(params[MIX]);
            *l = dry_l * (1.0 - mix) + echo_l * mix;
            *r = dry_r * (1.0 - mix) + echo_r * mix;
        }
    }
}
````

### FILE `crates/daw-plugins/src/eq.rs` (381 lines, 13.2 KB)

````rust
//! OverDAW EQ: a 5-band parametric equalizer (high-pass, two shelves, two
//! peaks) plus a low-pass, all bypassed when flat so unity settings are
//! bit-transparent.

use clack_plugin::plugin::features::{AUDIO_EFFECT, EQUALIZER, MIXING, STEREO};

use crate::dsp::{
    Smoothed, StereoBiquad, db_to_gain, high_shelf_coeffs, highpass_coeffs, low_shelf_coeffs,
    lowpass_coeffs, peaking_coeffs,
};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const HP_ON: usize = 0;
const HP_FREQ: usize = 1;
const LOW_FREQ: usize = 2;
const LOW_GAIN: usize = 3;
const LOW_MID_FREQ: usize = 4;
const LOW_MID_GAIN: usize = 5;
const LOW_MID_Q: usize = 6;
const HIGH_MID_FREQ: usize = 7;
const HIGH_MID_GAIN: usize = 8;
const HIGH_MID_Q: usize = 9;
const HIGH_FREQ: usize = 10;
const HIGH_GAIN: usize = 11;
const LP_ON: usize = 12;
const LP_FREQ: usize = 13;
const OUTPUT: usize = 14;

const SHELF_Q: f32 = core::f32::consts::FRAC_1_SQRT_2;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "HPF On", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(1, "HPF Freq", 20.0, 500.0, 80.0, Unit::Hertz),
    ParamSpec::new(2, "Low Freq", 30.0, 500.0, 100.0, Unit::Hertz),
    ParamSpec::new(3, "Low Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(4, "Low-Mid Freq", 100.0, 3000.0, 400.0, Unit::Hertz),
    ParamSpec::new(5, "Low-Mid Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(6, "Low-Mid Q", 0.3, 8.0, 1.0, Unit::Plain),
    ParamSpec::new(7, "High-Mid Freq", 500.0, 10_000.0, 2500.0, Unit::Hertz),
    ParamSpec::new(8, "High-Mid Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(9, "High-Mid Q", 0.3, 8.0, 1.0, Unit::Plain),
    ParamSpec::new(10, "High Freq", 2000.0, 18_000.0, 8000.0, Unit::Hertz),
    ParamSpec::new(11, "High Gain", -18.0, 18.0, 0.0, Unit::Decibels),
    ParamSpec::new(12, "LPF On", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
    ParamSpec::new(13, "LPF Freq", 1000.0, 20_000.0, 16_000.0, Unit::Hertz),
    ParamSpec::new(14, "Output", -18.0, 18.0, 0.0, Unit::Decibels),
];

/// Coefficient inputs a band was last computed from, to skip redundant work.
#[derive(Clone, Copy)]
struct BandCoeffs {
    freq: f32,
    gain_db: f32,
    q: f32,
}

impl BandCoeffs {
    const EMPTY: Self = Self {
        freq: f32::NAN,
        gain_db: f32::NAN,
        q: f32::NAN,
    };

    fn needs_update(self, freq: f32, gain_db: f32, q: f32) -> bool {
        !self.freq.is_finite()
            || (freq - self.freq).abs() > self.freq.abs() * 1e-4 + 0.01
            || (gain_db - self.gain_db).abs() > 1e-3
            || (q - self.q).abs() > 1e-4
    }
}

pub struct Eq {
    sample_rate: f32,
    high_pass: StereoBiquad,
    low_shelf: StereoBiquad,
    low_mid: StereoBiquad,
    high_mid: StereoBiquad,
    high_shelf: StereoBiquad,
    low_pass: StereoBiquad,
    high_pass_coeffs: BandCoeffs,
    low_coeffs: BandCoeffs,
    low_mid_coeffs: BandCoeffs,
    high_mid_coeffs: BandCoeffs,
    high_coeffs: BandCoeffs,
    low_pass_coeffs: BandCoeffs,
    hp_freq: Smoothed,
    low_freq: Smoothed,
    low_gain: Smoothed,
    low_mid_freq: Smoothed,
    low_mid_gain: Smoothed,
    low_mid_q: Smoothed,
    high_mid_freq: Smoothed,
    high_mid_gain: Smoothed,
    high_mid_q: Smoothed,
    high_freq: Smoothed,
    high_gain: Smoothed,
    lp_freq: Smoothed,
    output: Smoothed,
}

impl Eq {
    fn clamped_freq(freq: f32, sample_rate: f32) -> f32 {
        freq.clamp(10.0, sample_rate * 0.49)
    }
}

impl Kernel for Eq {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.eq",
        name: "OverDAW EQ",
        description: "5-band parametric equalizer with high/low-pass filters",
        features: &[AUDIO_EFFECT, EQUALIZER, MIXING, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let smoothed = || Smoothed::new(0.02, sample_rate);
        Self {
            sample_rate,
            high_pass: StereoBiquad::new(),
            low_shelf: StereoBiquad::new(),
            low_mid: StereoBiquad::new(),
            high_mid: StereoBiquad::new(),
            high_shelf: StereoBiquad::new(),
            low_pass: StereoBiquad::new(),
            high_pass_coeffs: BandCoeffs::EMPTY,
            low_coeffs: BandCoeffs::EMPTY,
            low_mid_coeffs: BandCoeffs::EMPTY,
            high_mid_coeffs: BandCoeffs::EMPTY,
            high_coeffs: BandCoeffs::EMPTY,
            low_pass_coeffs: BandCoeffs::EMPTY,
            hp_freq: smoothed(),
            low_freq: smoothed(),
            low_gain: smoothed(),
            low_mid_freq: smoothed(),
            low_mid_gain: smoothed(),
            low_mid_q: smoothed(),
            high_mid_freq: smoothed(),
            high_mid_gain: smoothed(),
            high_mid_q: smoothed(),
            high_freq: smoothed(),
            high_gain: smoothed(),
            lp_freq: smoothed(),
            output: smoothed(),
        }
    }

    fn reset(&mut self) {
        for band in [
            &mut self.high_pass,
            &mut self.low_shelf,
            &mut self.low_mid,
            &mut self.high_mid,
            &mut self.high_shelf,
            &mut self.low_pass,
        ] {
            band.reset();
        }
        for smoother in [
            &mut self.hp_freq,
            &mut self.low_freq,
            &mut self.low_gain,
            &mut self.low_mid_freq,
            &mut self.low_mid_gain,
            &mut self.low_mid_q,
            &mut self.high_mid_freq,
            &mut self.high_mid_gain,
            &mut self.high_mid_q,
            &mut self.high_freq,
            &mut self.high_gain,
            &mut self.lp_freq,
            &mut self.output,
        ] {
            smoother.reset();
        }
        self.high_pass_coeffs = BandCoeffs::EMPTY;
        self.low_coeffs = BandCoeffs::EMPTY;
        self.low_mid_coeffs = BandCoeffs::EMPTY;
        self.high_mid_coeffs = BandCoeffs::EMPTY;
        self.high_coeffs = BandCoeffs::EMPTY;
        self.low_pass_coeffs = BandCoeffs::EMPTY;
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let sr = self.sample_rate;
        let hp_on = params[HP_ON] >= 0.5;
        let lp_on = params[LP_ON] >= 0.5;
        // A bypassed band must not keep its delay registers: re-enabling it
        // would otherwise ring out whatever was in the filter when it was
        // switched off (audible as a stale tail / DC thump).
        if !hp_on {
            self.high_pass.reset();
            self.high_pass_coeffs = BandCoeffs::EMPTY;
        }
        if !lp_on {
            self.low_pass.reset();
            self.low_pass_coeffs = BandCoeffs::EMPTY;
        }
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let hp_freq = Self::clamped_freq(self.hp_freq.next(params[HP_FREQ]), sr);
            if self
                .high_pass_coeffs
                .needs_update(hp_freq, 0.0, core::f32::consts::FRAC_1_SQRT_2)
            {
                self.high_pass.set_coeffs(highpass_coeffs(
                    hp_freq,
                    core::f32::consts::FRAC_1_SQRT_2,
                    sr,
                ));
                self.high_pass_coeffs = BandCoeffs {
                    freq: hp_freq,
                    gain_db: 0.0,
                    q: core::f32::consts::FRAC_1_SQRT_2,
                };
            }
            let low_freq = Self::clamped_freq(self.low_freq.next(params[LOW_FREQ]), sr);
            let low_gain = self.low_gain.next(params[LOW_GAIN]);
            if self.low_coeffs.needs_update(low_freq, low_gain, SHELF_Q) {
                self.low_shelf
                    .set_coeffs(low_shelf_coeffs(low_freq, low_gain, SHELF_Q, sr));
                self.low_coeffs = BandCoeffs {
                    freq: low_freq,
                    gain_db: low_gain,
                    q: SHELF_Q,
                };
            }
            let low_mid_freq = Self::clamped_freq(self.low_mid_freq.next(params[LOW_MID_FREQ]), sr);
            let low_mid_gain = self.low_mid_gain.next(params[LOW_MID_GAIN]);
            let low_mid_q = self.low_mid_q.next(params[LOW_MID_Q]);
            if self
                .low_mid_coeffs
                .needs_update(low_mid_freq, low_mid_gain, low_mid_q)
            {
                self.low_mid
                    .set_coeffs(peaking_coeffs(low_mid_freq, low_mid_gain, low_mid_q, sr));
                self.low_mid_coeffs = BandCoeffs {
                    freq: low_mid_freq,
                    gain_db: low_mid_gain,
                    q: low_mid_q,
                };
            }
            let high_mid_freq =
                Self::clamped_freq(self.high_mid_freq.next(params[HIGH_MID_FREQ]), sr);
            let high_mid_gain = self.high_mid_gain.next(params[HIGH_MID_GAIN]);
            let high_mid_q = self.high_mid_q.next(params[HIGH_MID_Q]);
            if self
                .high_mid_coeffs
                .needs_update(high_mid_freq, high_mid_gain, high_mid_q)
            {
                self.high_mid.set_coeffs(peaking_coeffs(
                    high_mid_freq,
                    high_mid_gain,
                    high_mid_q,
                    sr,
                ));
                self.high_mid_coeffs = BandCoeffs {
                    freq: high_mid_freq,
                    gain_db: high_mid_gain,
                    q: high_mid_q,
                };
            }
            let high_freq = Self::clamped_freq(self.high_freq.next(params[HIGH_FREQ]), sr);
            let high_gain = self.high_gain.next(params[HIGH_GAIN]);
            if self.high_coeffs.needs_update(high_freq, high_gain, SHELF_Q) {
                self.high_shelf
                    .set_coeffs(high_shelf_coeffs(high_freq, high_gain, SHELF_Q, sr));
                self.high_coeffs = BandCoeffs {
                    freq: high_freq,
                    gain_db: high_gain,
                    q: SHELF_Q,
                };
            }
            let lp_freq = Self::clamped_freq(self.lp_freq.next(params[LP_FREQ]), sr);
            if self
                .low_pass_coeffs
                .needs_update(lp_freq, 0.0, core::f32::consts::FRAC_1_SQRT_2)
            {
                self.low_pass.set_coeffs(lowpass_coeffs(
                    lp_freq,
                    core::f32::consts::FRAC_1_SQRT_2,
                    sr,
                ));
                self.low_pass_coeffs = BandCoeffs {
                    freq: lp_freq,
                    gain_db: 0.0,
                    q: core::f32::consts::FRAC_1_SQRT_2,
                };
            }

            // One non-finite sample would poison every band's DF2T state
            // until reset; sanitize at the input.
            let mut sample = (
                if l.is_finite() { *l } else { 0.0 },
                if r.is_finite() { *r } else { 0.0 },
            );
            if hp_on {
                sample = self.high_pass.process(sample.0, sample.1);
            }
            if low_gain.abs() >= 0.01 {
                sample = self.low_shelf.process(sample.0, sample.1);
            }
            if low_mid_gain.abs() >= 0.01 {
                sample = self.low_mid.process(sample.0, sample.1);
            }
            if high_mid_gain.abs() >= 0.01 {
                sample = self.high_mid.process(sample.0, sample.1);
            }
            if high_gain.abs() >= 0.01 {
                sample = self.high_shelf.process(sample.0, sample.1);
            }
            if lp_on {
                sample = self.low_pass.process(sample.0, sample.1);
            }
            let output_gain = db_to_gain(self.output.next(params[OUTPUT]));
            *l = sample.0 * output_gain;
            *r = sample.1 * output_gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<f32> {
        Eq::INFO
            .params
            .iter()
            .map(|spec| spec.default as f32)
            .collect()
    }

    #[test]
    fn toggling_hpf_resets_its_delay_state() {
        // Audit #28: a bypassed biquad must not keep ringing when re-enabled.
        let mut eq = Eq::new(48_000.0, 512);
        let mut params = defaults();
        params[HP_ON] = 1.0;
        let mut left = vec![1.0_f32; 512];
        let mut right = vec![1.0_f32; 512];
        eq.render(&params, &mut left, &mut right);

        params[HP_ON] = 0.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);

        params[HP_ON] = 1.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);
        assert!(
            left.iter().chain(&right).all(|sample| *sample == 0.0),
            "HPF re-enabled with stale state: {:?}",
            &left[..8]
        );
    }

    #[test]
    fn toggling_lpf_resets_its_delay_state() {
        let mut eq = Eq::new(48_000.0, 512);
        let mut params = defaults();
        params[LP_ON] = 1.0;
        let mut left = vec![1.0_f32; 512];
        let mut right = vec![1.0_f32; 512];
        eq.render(&params, &mut left, &mut right);

        params[LP_ON] = 0.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);

        params[LP_ON] = 1.0;
        left.fill(0.0);
        right.fill(0.0);
        eq.render(&params, &mut left, &mut right);
        assert!(left.iter().chain(&right).all(|sample| *sample == 0.0));
    }
}
````

### FILE `crates/daw-plugins/src/limiter.rs` (208 lines, 7.3 KB)

````rust
//! OverDAW Limiter: a stereo-linked lookahead brickwall limiter. The input
//! is delayed by the lookahead while a sliding-window peak detector looks
//! ahead, so gain reductions land instantly on the delayed signal — output
//! never overshoots the ceiling on transients.

use clack_plugin::plugin::features::{AUDIO_EFFECT, LIMITER, MASTERING, STEREO};

use crate::dsp::{Smoothed, db_to_gain, gain_to_db, smoothing_coefficient};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const DRIVE: usize = 0;
const CEILING: usize = 1;
const RELEASE: usize = 2;
const SOFT_CLIP: usize = 3;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Input Drive", 0.0, 24.0, 0.0, Unit::Decibels),
    ParamSpec::new(1, "Ceiling", -12.0, 0.0, -0.3, Unit::Decibels),
    ParamSpec::new(2, "Release", 10.0, 1000.0, 80.0, Unit::Milliseconds),
    ParamSpec::new(3, "Soft Clip", 0.0, 1.0, 0.0, Unit::Plain).stepped(),
];

/// Fixed lookahead in milliseconds.
pub const LOOKAHEAD_SECS: f32 = 0.005;

fn soft_clip(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= 0.7 {
        sample
    } else {
        sample.signum() * (0.7 + 0.3 * ((magnitude - 0.7) / 0.3).tanh())
    }
}

pub struct Limiter {
    sample_rate: f32,
    lookahead: usize,
    /// Delay line of driven input frames, `lookahead + 1` long.
    delay: Vec<(f32, f32)>,
    write_pos: usize,
    /// Monotonic deque of (sample index, peak) in a fixed circular buffer.
    deque: Vec<(u64, f32)>,
    deque_head: usize,
    deque_len: usize,
    index: u64,
    /// Current applied gain (linear, <= 1): the lookahead-length moving
    /// average of `env`, so reductions ramp over the full lookahead window
    /// instead of stepping (click-free).
    gain: f32,
    /// Instant-attack/exponential-release gain envelope (pre-averaging).
    env: f32,
    /// Ring of recent gain targets, `lookahead + 1` long, preallocated.
    gain_ring: Vec<f32>,
    gain_pos: usize,
    gain_sum: f64,
    drive: Smoothed,
}

impl Limiter {
    /// The gain reduction currently being applied, in dB (positive = reducing).
    pub fn reduction_db(&self) -> f32 {
        -gain_to_db(self.gain)
    }

    fn deque_push(&mut self, index: u64, level: f32) {
        let capacity = self.deque.len();
        while self.deque_len > 0 {
            let back = self.deque[(self.deque_head + self.deque_len - 1) % capacity];
            if back.1 > level {
                break;
            }
            self.deque_len -= 1;
        }
        self.deque[(self.deque_head + self.deque_len) % capacity] = (index, level);
        self.deque_len += 1;
    }

    fn deque_front(&self) -> (u64, f32) {
        self.deque[self.deque_head]
    }

    fn deque_pop_front(&mut self) {
        self.deque_head = (self.deque_head + 1) % self.deque.len();
        self.deque_len -= 1;
    }
}

impl Kernel for Limiter {
    fn publish_meter(&self) -> u32 {
        self.reduction_db().to_bits()
    }

    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.limiter",
        name: "OverDAW Limiter",
        description: "Lookahead brickwall limiter with drive, ceiling and soft clipping",
        features: &[AUDIO_EFFECT, LIMITER, MASTERING, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn latency_samples(sample_rate: f32) -> u32 {
        ((LOOKAHEAD_SECS * sample_rate).round() as usize).max(1) as u32
    }

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let lookahead = Self::latency_samples(sample_rate) as usize;
        Self {
            sample_rate,
            lookahead,
            delay: vec![(0.0, 0.0); lookahead + 1],
            write_pos: 0,
            deque: vec![(0, 0.0); lookahead + 2],
            deque_head: 0,
            deque_len: 0,
            index: 0,
            gain: 1.0,
            env: 1.0,
            gain_ring: vec![1.0; lookahead + 1],
            gain_pos: 0,
            gain_sum: (lookahead + 1) as f64,
            drive: Smoothed::new(0.005, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.delay.fill((0.0, 0.0));
        self.write_pos = 0;
        self.deque_head = 0;
        self.deque_len = 0;
        self.index = 0;
        self.gain = 1.0;
        self.env = 1.0;
        self.gain_ring.fill(1.0);
        self.gain_pos = 0;
        self.gain_sum = self.gain_ring.len() as f64;
        self.drive.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let ceiling = db_to_gain(params[CEILING]);
        let release_coeff = smoothing_coefficient(params[RELEASE] * 0.001, self.sample_rate);
        let soft = params[SOFT_CLIP] >= 0.5;
        let delay_len = self.delay.len();
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let drive_gain = db_to_gain(self.drive.next(params[DRIVE]));
            // Non-finite input must never poison the detector or delay line.
            let sanitize = |v: f32| if v.is_finite() { v } else { 0.0 };
            let (mut in_l, mut in_r) = (sanitize(*l * drive_gain), sanitize(*r * drive_gain));
            if soft {
                in_l = soft_clip(in_l);
                in_r = soft_clip(in_r);
            }
            let level = in_l.abs().max(in_r.abs());
            let index = self.index;
            self.index += 1;

            // Sliding-window peak over [index - lookahead, index].
            self.deque_push(index, level);
            while self.deque_len > 0 && self.deque_front().0 + (self.lookahead as u64) < index {
                self.deque_pop_front();
            }
            let peak = if self.deque_len > 0 {
                self.deque_front().1
            } else {
                level
            };
            let allowed = (ceiling / peak.max(1e-12)).min(1.0);
            // Instant attack / exponential release envelope, then applied
            // through the lookahead-length moving average: the sliding peak
            // holds `allowed` for the whole window, so the applied gain
            // ramps across the full lookahead instead of stepping in one
            // sample (which clicked on the still-exiting pre-transient).
            if allowed < self.env {
                self.env = allowed;
            } else {
                self.env += (allowed - self.env) * release_coeff;
            }
            let ring_len = self.gain_ring.len();
            let evicted = self.gain_ring[self.gain_pos];
            self.gain_sum += f64::from(self.env) - f64::from(evicted);
            self.gain_ring[self.gain_pos] = self.env;
            self.gain_pos = (self.gain_pos + 1) % ring_len;
            let applied = (self.gain_sum / ring_len as f64) as f32;
            self.gain = applied.clamp(0.0, 1.0);

            self.delay[self.write_pos] = (in_l, in_r);
            let read_pos = (self.write_pos + delay_len - self.lookahead) % delay_len;
            let (delayed_l, delayed_r) = self.delay[read_pos];
            self.write_pos = (self.write_pos + 1) % delay_len;
            *l = delayed_l * self.gain;
            *r = delayed_r * self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_clip_is_identity_below_the_knee_and_bounded_above_it() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert!(soft_clip(2.0) < 1.0 && soft_clip(2.0) > 0.7);
        assert!((soft_clip(-2.0) + soft_clip(2.0)).abs() < 1e-6);
    }
}
````

### FILE `crates/daw-plugins/src/reverb.rs` (228 lines, 7.9 KB)

````rust
//! OverDAW Reverb: a stereo Freeverb-style room with pre-delay and width.

use clack_plugin::plugin::features::{AUDIO_EFFECT, REVERB, STEREO};

use crate::delay::{MAX_TAIL_SECONDS, tail_from_feedback};
use crate::dsp::Smoothed;
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const SIZE: usize = 0;
const DAMPING: usize = 1;
const PREDELAY: usize = 2;
const WIDTH: usize = 3;
const MIX: usize = 4;

pub(crate) const MIX_ID: u32 = 4;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Size", 0.0, 1.0, 0.7, Unit::Percent),
    ParamSpec::new(1, "Damping", 0.0, 1.0, 0.4, Unit::Percent),
    ParamSpec::new(2, "Pre-delay", 0.0, 100.0, 12.0, Unit::Milliseconds),
    ParamSpec::new(3, "Width", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(MIX_ID, "Mix", 0.0, 1.0, 0.3, Unit::Percent),
];

/// Freeverb comb and all-pass lengths at 44.1 kHz; the right channel adds `STEREO_SPREAD`.
const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
const INPUT_GAIN: f32 = 0.015;
const WET_SCALE: f32 = 3.0;

struct Comb {
    buf: Box<[f32]>,
    idx: usize,
    store: f32,
}

impl Comb {
    #[inline]
    fn process(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.idx];
        self.store = out * (1.0 - damp) + self.store * damp;
        if self.store.abs() < 1e-20 {
            self.store = 0.0;
        }
        self.buf[self.idx] = input + self.store * feedback;
        self.idx = (self.idx + 1) % self.buf.len();
        out
    }
}

struct AllPass {
    buf: Box<[f32]>,
    idx: usize,
}

impl AllPass {
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let delayed = if delayed.abs() < 1e-20 { 0.0 } else { delayed };
        self.buf[self.idx] = input + delayed * 0.5;
        self.idx = (self.idx + 1) % self.buf.len();
        delayed - input
    }
}

pub struct Reverb {
    sample_rate: f32,
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<AllPass>; 2],
    predelay: Box<[f32]>,
    predelay_write: usize,
    mix: Smoothed,
    width: Smoothed,
    /// 1-pole DC blocker state per wet channel (`x1`, `y1`).
    dc_x1: [f32; 2],
    dc_y1: [f32; 2],
}

impl Kernel for Reverb {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.reverb",
        name: "OverDAW Reverb",
        description: "Stereo room reverb with pre-delay and width; set Mix to 100 % on a return track",
        features: &[AUDIO_EFFECT, REVERB, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        let scale = |len: usize| ((len as f32 * sample_rate / 44_100.0).round() as usize).max(1);
        let channel = |spread: usize| {
            let combs = COMB_TUNING
                .iter()
                .map(|&len| Comb {
                    buf: vec![0.0; scale(len + spread)].into_boxed_slice(),
                    idx: 0,
                    store: 0.0,
                })
                .collect();
            let allpasses = ALLPASS_TUNING
                .iter()
                .map(|&len| AllPass {
                    buf: vec![0.0; scale(len + spread)].into_boxed_slice(),
                    idx: 0,
                })
                .collect();
            (combs, allpasses)
        };
        let (combs_l, allpasses_l) = channel(0);
        let (combs_r, allpasses_r) = channel(STEREO_SPREAD);
        Self {
            sample_rate,
            combs: [combs_l, combs_r],
            allpasses: [allpasses_l, allpasses_r],
            predelay: vec![0.0; (0.1 * sample_rate) as usize + 2].into_boxed_slice(),
            predelay_write: 0,
            mix: Smoothed::new(0.02, sample_rate),
            width: Smoothed::new(0.02, sample_rate),
            dc_x1: [0.0; 2],
            dc_y1: [0.0; 2],
        }
    }

    fn tail_frames(&self, params: &[f32]) -> u32 {
        // The longest comb sets the decay: each pass through it scales the
        // signal by the comb feedback (the damping low-pass has unity DC gain).
        let longest_comb = self.combs.iter().flatten().map(|comb| comb.buf.len()).max();
        let Some(longest_comb) = longest_comb else {
            return 0;
        };
        let feedback = f64::from(params[SIZE]) * 0.28 + 0.7;
        let decay = tail_from_feedback(
            longest_comb as f64,
            feedback,
            f64::from(params[MIX]),
            f64::from(self.sample_rate),
        );
        if decay == 0 {
            return 0;
        }
        // Pre-delay and the all-pass diffusers delay the decay further.
        let predelay = (f64::from(params[PREDELAY]) * 0.001 * f64::from(self.sample_rate)) as u32;
        let diffusion: usize = self
            .allpasses
            .iter()
            .flatten()
            .map(|ap| ap.buf.len())
            .max()
            .unwrap_or(0)
            * ALLPASS_TUNING.len();
        let cap = (MAX_TAIL_SECONDS * f64::from(self.sample_rate)) as u32;
        decay
            .saturating_add(predelay)
            .saturating_add(diffusion as u32)
            .min(cap)
    }

    fn reset(&mut self) {
        for comb in self.combs.iter_mut().flatten() {
            comb.buf.fill(0.0);
            comb.store = 0.0;
        }
        for allpass in self.allpasses.iter_mut().flatten() {
            allpass.buf.fill(0.0);
        }
        self.predelay.fill(0.0);
        self.mix.reset();
        self.width.reset();
        self.dc_x1 = [0.0; 2];
        self.dc_y1 = [0.0; 2];
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let feedback = params[SIZE] * 0.28 + 0.7;
        let damp = params[DAMPING] * 0.4;
        let len = self.predelay.len();
        let delay = ((params[PREDELAY] * 0.001 * self.sample_rate) as usize).min(len - 1);
        let [combs_l, combs_r] = &mut self.combs;
        let [allpasses_l, allpasses_r] = &mut self.allpasses;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };
            self.predelay[self.predelay_write] = (dry_l + dry_r) * INPUT_GAIN;
            let input = self.predelay[(self.predelay_write + len - delay) % len];
            self.predelay_write = (self.predelay_write + 1) % len;

            let mut wet_l: f32 = combs_l
                .iter_mut()
                .map(|comb| comb.process(input, feedback, damp))
                .sum();
            let mut wet_r: f32 = combs_r
                .iter_mut()
                .map(|comb| comb.process(input, feedback, damp))
                .sum();
            for allpass in allpasses_l.iter_mut() {
                wet_l = allpass.process(wet_l);
            }
            for allpass in allpasses_r.iter_mut() {
                wet_r = allpass.process(wet_r);
            }
            // Width blends each side toward the mid signal.
            let width = self.width.next(params[WIDTH]);
            let mid = (wet_l + wet_r) * 0.5;
            let wet_l = mid + (wet_l - mid) * width;
            let wet_r = mid + (wet_r - mid) * width;
            // 1-pole DC blocker on the wet output: constant DC input
            // otherwise accumulates ~36x inside the comb bank.
            let block = |x: f32, x1: &mut f32, y1: &mut f32| {
                let mut y = x - *x1 + 0.995 * *y1;
                if y.abs() < 1e-20 {
                    y = 0.0;
                }
                *x1 = x;
                *y1 = y;
                y
            };
            let wet_l = block(wet_l, &mut self.dc_x1[0], &mut self.dc_y1[0]);
            let wet_r = block(wet_r, &mut self.dc_x1[1], &mut self.dc_y1[1]);

            let mix = self.mix.next(params[MIX]);
            *l = dry_l * (1.0 - mix) + wet_l * WET_SCALE * mix;
            *r = dry_r * (1.0 - mix) + wet_r * WET_SCALE * mix;
        }
    }
}
````

### FILE `crates/daw-plugins/src/saturator.rs` (303 lines, 10.9 KB)

````rust
//! OverDAW Saturator: a stereo-linked tanh soft-clipping saturator
//! (tape-style) with drive, a darkening tone low-pass, output gain and
//! a dry/wet mix.

use clack_plugin::plugin::features::{AUDIO_EFFECT, DISTORTION, STEREO};

use crate::dsp::{Smoothed, db_to_gain};
use crate::framework::{Kernel, ParamSpec, PluginInfo, Unit};

const DRIVE: usize = 0;
const MIX: usize = 1;
const TONE: usize = 2;
const OUTPUT: usize = 3;

const PARAMS: &[ParamSpec] = &[
    ParamSpec::new(0, "Drive", 0.0, 30.0, 6.0, Unit::Decibels),
    ParamSpec::new(1, "Mix", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(2, "Tone", 0.0, 1.0, 1.0, Unit::Percent),
    ParamSpec::new(3, "Output", -24.0, 24.0, 0.0, Unit::Decibels),
];

/// Tone knob endpoints: the knob maps exponentially between these cutoffs.
const TONE_MIN_HZ: f32 = 300.0;
const TONE_MAX_HZ: f32 = 18_000.0;

/// Tone filter states below this magnitude are flushed to zero (denormals).
const DENORMAL_FLUSH: f32 = 1e-18;

pub struct Saturator {
    sample_rate: f32,
    /// One-pole tone low-pass state, one per channel.
    tone_left: f32,
    tone_right: f32,
    drive: Smoothed,
    mix: Smoothed,
    tone: Smoothed,
    output: Smoothed,
}

/// Tone knob (0..1) to low-pass cutoff in Hz, exponentially mapped so the
/// knob travels evenly in octaves.
fn tone_cutoff(tone: f32) -> f32 {
    TONE_MIN_HZ * (TONE_MAX_HZ / TONE_MIN_HZ).powf(tone.clamp(0.0, 1.0))
}

/// One-pole low-pass coefficient for `cutoff_hz` at `sample_rate`.
fn tone_coefficient(cutoff_hz: f32, sample_rate: f32) -> f32 {
    let coeff = 1.0 - (-2.0 * core::f32::consts::PI * cutoff_hz / sample_rate.max(1.0)).exp();
    coeff.clamp(0.0, 1.0)
}

/// Parameter value clamped to its spec range; non-finite values fall back
/// to the default (the framework clamps host values too, but kernels are
/// also driven directly in tests).
fn clamped_param(params: &[f32], index: usize) -> f32 {
    let spec = &PARAMS[index];
    let value = params.get(index).copied().unwrap_or(spec.default as f32);
    if value.is_finite() {
        value.clamp(spec.min as f32, spec.max as f32)
    } else {
        spec.default as f32
    }
}

impl Saturator {
    /// One tone-filter step, flushing denormal state to silence.
    fn tone_step(state: &mut f32, input: f32, coeff: f32) -> f32 {
        *state += coeff * (input - *state);
        if !state.is_finite() || state.abs() < DENORMAL_FLUSH {
            *state = 0.0;
        }
        *state
    }
}

impl Kernel for Saturator {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.saturator",
        name: "Saturator",
        description: "Tanh soft-clip saturation with drive, tone and output gain",
        features: &[AUDIO_EFFECT, DISTORTION, STEREO],
        instrument: false,
        has_sidechain: false,
        params: PARAMS,
    };

    fn new(sample_rate: f32, _max_frames: usize) -> Self {
        Self {
            sample_rate,
            tone_left: 0.0,
            tone_right: 0.0,
            drive: Smoothed::new(0.02, sample_rate),
            mix: Smoothed::new(0.02, sample_rate),
            tone: Smoothed::new(0.02, sample_rate),
            output: Smoothed::new(0.02, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.tone_left = 0.0;
        self.tone_right = 0.0;
        self.drive.reset();
        self.mix.reset();
        self.tone.reset();
        self.output.reset();
    }

    fn render(&mut self, params: &[f32], left: &mut [f32], right: &mut [f32]) {
        let drive_db = clamped_param(params, DRIVE);
        let mix_target = clamped_param(params, MIX);
        let tone_target = clamped_param(params, TONE);
        let output_db = clamped_param(params, OUTPUT);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            // Stereo-linked: every smoothed value (and so every gain and
            // filter coefficient) advances once per sample and serves
            // both channels identically; only the tone state is per-channel.
            let drive_gain = db_to_gain(self.drive.next(drive_db));
            let mix = self.mix.next(mix_target).clamp(0.0, 1.0);
            let tone = self.tone.next(tone_target).clamp(0.0, 1.0);
            let coeff = tone_coefficient(tone_cutoff(tone), self.sample_rate);
            let output_gain = db_to_gain(self.output.next(output_db));

            // Non-finite input is silence, never passed through or into
            // the tone filter state.
            let dry_l = if l.is_finite() { *l } else { 0.0 };
            let dry_r = if r.is_finite() { *r } else { 0.0 };

            let wet_l = Self::tone_step(&mut self.tone_left, (dry_l * drive_gain).tanh(), coeff);
            let wet_r = Self::tone_step(&mut self.tone_right, (dry_r * drive_gain).tanh(), coeff);

            let wet_l = wet_l * output_gain;
            let wet_r = wet_r * output_gain;
            *l = dry_l * (1.0 - mix) + wet_l * mix;
            *r = dry_r * (1.0 - mix) + wet_r * mix;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn defaults() -> Vec<f32> {
        PARAMS.iter().map(|spec| spec.default as f32).collect()
    }

    fn sine(freq: f32, seconds: f32, amplitude: f32) -> Vec<f32> {
        let frames = (SR * seconds) as usize;
        (0..frames)
            .map(|i| (2.0 * core::f32::consts::PI * freq * i as f32 / SR).sin() * amplitude)
            .collect()
    }

    fn render(input: &[f32], params: &[f32]) -> Vec<f32> {
        let mut saturator = Saturator::new(SR, 512);
        let (mut left, mut right) = (input.to_vec(), input.to_vec());
        saturator.render(params, &mut left, &mut right);
        assert_eq!(left, right, "linked channels must stay linked");
        left
    }

    fn rms_tail(samples: &[f32]) -> f32 {
        let tail = &samples[samples.len() / 2..];
        (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt()
    }

    /// Magnitude of the `freq` component over a whole number of cycles.
    fn component_magnitude(samples: &[f32], freq: f32) -> f64 {
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        for (i, sample) in samples.iter().enumerate() {
            let phase = 2.0 * core::f64::consts::PI * f64::from(freq) * i as f64 / f64::from(SR);
            re += f64::from(*sample) * phase.cos();
            im -= f64::from(*sample) * phase.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / samples.len() as f64
    }

    #[test]
    fn silence_in_is_silence_out() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        let output = render(&vec![0.0; 4096], &params);
        assert!(output.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn mix_zero_is_exact_dry_passthrough() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        params[MIX] = 0.0;
        params[TONE] = 0.0;
        params[OUTPUT] = 24.0;
        let input = sine(440.0, 0.25, 0.8);
        let output = render(&input, &params);
        assert_eq!(output, input, "Mix=0 must pass the dry signal exactly");
    }

    #[test]
    fn hot_input_stays_bounded_and_finite() {
        let mut params = defaults();
        params[DRIVE] = 30.0;
        // Hot sustained signal, including non-finite samples that must be
        // silenced rather than poison the tone state.
        let mut input = sine(440.0, 0.5, 4.0);
        input[100] = f32::NAN;
        input[101] = f32::INFINITY;
        input[102] = f32::NEG_INFINITY;
        for tone in [0.0, 1.0] {
            params[TONE] = tone;
            let output = render(&input, &params);
            assert!(
                output.iter().all(|s| s.is_finite()),
                "tone {tone}: non-finite output"
            );
            // tanh bounds the wet path to +/-1 and the tone filter is a
            // convex blend of wet samples, so |out| <= 1 at 0 dB output
            // (the default) even for +/-4 hot input at max drive.
            let peak = output.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
            assert!(
                peak <= 1.0 + 1e-6,
                "tone {tone}: peak {peak} exceeds tanh bound"
            );
        }
    }

    #[test]
    fn increasing_drive_increases_saturation() {
        let input = sine(440.0, 1.0, 0.5);
        let third_harmonic_ratio = |drive_db: f32| {
            let mut params = defaults();
            params[DRIVE] = drive_db;
            let output = render(&input, &params);
            let tail = &output[output.len() / 2..];
            component_magnitude(tail, 1320.0) / component_magnitude(tail, 440.0)
        };
        let gentle = third_harmonic_ratio(0.0);
        let heavy = third_harmonic_ratio(30.0);
        assert!(
            heavy > gentle * 5.0 && heavy > 0.15,
            "3rd harmonic should grow with drive: {gentle} vs {heavy}"
        );
    }

    #[test]
    fn tone_darkens_high_frequency_energy() {
        // 8 kHz is far above the fully-closed 300 Hz tone cutoff and well
        // inside the fully-open 18 kHz cutoff.
        let input = sine(8000.0, 1.0, 0.5);
        let mut params = defaults();
        params[DRIVE] = 12.0;
        params[TONE] = 1.0;
        let open = rms_tail(&render(&input, &params));
        params[TONE] = 0.0;
        let dark = rms_tail(&render(&input, &params));
        assert!(
            dark < open * 0.25,
            "closed tone should remove HF energy: open {open} vs dark {dark}"
        );
    }

    #[test]
    fn output_gain_scales_level_as_expected() {
        let input = sine(440.0, 1.0, 0.5);
        let mut params = defaults();
        params[OUTPUT] = 0.0;
        let unity = rms_tail(&render(&input, &params));
        params[OUTPUT] = 12.0;
        let boosted = rms_tail(&render(&input, &params));
        let expected = db_to_gain(12.0);
        let ratio = boosted / unity;
        assert!(
            (ratio / expected - 1.0).abs() < 0.01,
            "+12 dB output should scale by {expected}, got {ratio}"
        );
    }

    #[test]
    fn extreme_param_values_are_clamped_and_safe() {
        let input = sine(440.0, 0.25, 4.0);
        // Out-of-range values clamp to the spec range (drive 30, tone 0,
        // output 24); non-finite values fall back to the defaults
        // (drive 6, mix 1, tone 1, output 0). Either way the output must
        // stay finite and within the tanh-times-output-gain bound.
        for params in [
            vec![1e9, -3.0, -50.0, 1e9],
            vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
            vec![-1e9, 99.0, 99.0, -1e9],
        ] {
            let mut saturator = Saturator::new(SR, 512);
            let (mut left, mut right) = (input.clone(), input.clone());
            saturator.render(&params, &mut left, &mut right);
            let bound = db_to_gain(params[OUTPUT].clamp(-24.0, 24.0)) + 1.0;
            assert!(
                left.iter()
                    .chain(&right)
                    .all(|s| s.is_finite() && s.abs() <= bound.max(1.0 + 1e-6)),
                "params {params:?} produced unbounded output"
            );
        }
    }
}
````

### FILE `crates/daw-plugins/src/test_plugins.rs` (102 lines, 2.7 KB)

````rust
//! Deliberately misbehaving CLAP plug-ins for isolation tests (Plan 7.4,
//! milestone 1). **Only compiled with the `test-plugins` feature** and only
//! meant to be loaded by the probe worker or the future out-of-process host:
//! one aborts the process, one hangs, one exceeds a real-time deadline.
//!
//! Build the bundle with:
//!
//! ```text
//! cargo build -p overdaw-clap --features test-plugins
//! ```

use std::time::Duration;

use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};

use crate::framework::{Kernel, PluginInfo};

pub struct CrashPlugin {
    blocks: u64,
}

impl Kernel for CrashPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.crash",
        name: "OverDAW Test Crash",
        description: "Aborts the host process after a few blocks (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self { blocks: 0 }
    }

    fn reset(&mut self) {
        self.blocks = 0;
    }

    fn render(&mut self, _params: &[f32], left: &mut [f32], right: &mut [f32]) {
        self.blocks += 1;
        if self.blocks > 2 {
            // A real segfault, from the host's point of view.
            std::process::abort();
        }
        left.fill(0.0);
        right.fill(0.0);
    }
}

pub struct HangPlugin;

impl Kernel for HangPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.hang",
        name: "OverDAW Test Hang",
        description: "Blocks forever in process() (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self
    }

    fn reset(&mut self) {}

    fn render(&mut self, _params: &[f32], _left: &mut [f32], _right: &mut [f32]) {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}

pub struct SlowPlugin;

impl Kernel for SlowPlugin {
    const INFO: PluginInfo = PluginInfo {
        id: "org.overdaw.test.slow",
        name: "OverDAW Test Slow",
        description: "Takes 20 ms per block regardless of block size (isolation tests only)",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    };

    fn new(_sample_rate: f32, _max_frames: usize) -> Self {
        Self
    }

    fn reset(&mut self) {}

    fn render(&mut self, _params: &[f32], left: &mut [f32], right: &mut [f32]) {
        std::thread::sleep(Duration::from_millis(20));
        left.fill(0.0);
        right.fill(0.0);
    }
}
````

