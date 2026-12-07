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
mod drums;
pub mod dsp;
mod framework;
mod keys;

pub use chorus::Chorus;
pub use compressor::Compressor;
pub use drums::Drums;
pub use framework::{BuiltinPlugin, Kernel, MAX_PARAMS, ParamSpec, PluginInfo, Unit};
pub use keys::FmKeys;

pub const VENDOR: &str = "OverDAW";
pub const URL: &str = "https://github.com/overdaw";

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
        Self {
            plugins: vec![
                Self::entry::<Drums>(),
                Self::entry::<FmKeys>(),
                Self::entry::<Chorus>(),
                Self::entry::<Compressor>(),
            ],
        }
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
}
