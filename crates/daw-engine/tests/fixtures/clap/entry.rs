//! Standalone CLAP bundle for tests that need another company's plug-ins:
//! OverDAW's own devices, loaded from a file as any other CLAP is, and a few
//! that misbehave. The fixture reports only initialization PIDs.
use clack_plugin::entry::prelude::*;
use clack_plugin::host::HostInfo;
use clack_plugin::plugin::features::{AUDIO_EFFECT, INSTRUMENT, STEREO};
use clack_plugin::plugin::{PluginDescriptor, PluginInstance};
use daw_plugins::{BuiltinPlugin, Kernel, OverDawFactory, PluginInfo};
use std::ffi::CStr;
use std::io::Write;

const fn effect(id: &'static str, name: &'static str) -> PluginInfo {
    PluginInfo {
        id,
        name,
        description: "For tests only",
        features: &[AUDIO_EFFECT, STEREO],
        instrument: false,
        has_sidechain: false,
        params: &[],
    }
}

/// Ends its process after a few blocks.
struct Crash(u32);
impl Kernel for Crash {
    const INFO: PluginInfo = effect("org.overdaw.test.crash", "Test Crash");
    fn new(_: f32, _: usize) -> Self {
        Self(0)
    }
    fn reset(&mut self) {}
    fn render(&mut self, _: &[f32], _: &mut [f32], _: &mut [f32]) {
        self.0 += 1;
        if self.0 > 2 {
            std::process::abort();
        }
    }
}

/// Never comes back from its third block.
struct Hang(u32);
impl Kernel for Hang {
    const INFO: PluginInfo = effect("org.overdaw.test.hang", "Test Hang");
    fn new(_: f32, _: usize) -> Self {
        Self(0)
    }
    fn reset(&mut self) {}
    fn render(&mut self, _: &[f32], _: &mut [f32], _: &mut [f32]) {
        self.0 += 1;
        if self.0 > 2 {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
    }
}

/// Ends its process before it is ready.
struct WontOpen;
impl Kernel for WontOpen {
    const INFO: PluginInfo = effect("org.overdaw.test.wont-open", "Test Won't Open");
    fn new(_: f32, _: usize) -> Self {
        std::process::abort();
    }
    fn reset(&mut self) {}
    fn render(&mut self, _: &[f32], _: &mut [f32], _: &mut [f32]) {}
}

/// Runs without an error or a sound, as an unlicensed instrument does.
struct Silent;
impl Kernel for Silent {
    const INFO: PluginInfo = PluginInfo {
        features: &[INSTRUMENT, STEREO],
        instrument: true,
        ..effect("org.overdaw.test.silent", "Test Silent")
    };
    fn new(_: f32, _: usize) -> Self {
        Self
    }
    fn reset(&mut self) {}
    fn render(&mut self, _: &[f32], left: &mut [f32], right: &mut [f32]) {
        left.fill(0.);
        right.fill(0.);
    }
}

type Create = for<'a> fn(HostInfo<'a>, &'a PluginDescriptor) -> PluginInstance<'a>;

struct Factory {
    devices: OverDawFactory,
    faulty: Vec<(PluginDescriptor, Create)>,
}

impl Factory {
    fn entry<K: Kernel>() -> (PluginDescriptor, Create) {
        (K::INFO.descriptor(), BuiltinPlugin::<K>::instantiate)
    }
}

impl PluginFactoryImpl for Factory {
    fn plugin_count(&self) -> u32 {
        self.devices.plugin_count() + self.faulty.len() as u32
    }
    fn plugin_descriptor(&self, index: u32) -> Option<&PluginDescriptor> {
        let own = self.devices.plugin_count();
        match index.checked_sub(own) {
            None => self.devices.plugin_descriptor(index),
            Some(index) => self.faulty.get(index as usize).map(|(info, _)| info),
        }
    }
    fn create_plugin<'a>(&'a self, host: HostInfo<'a>, id: &CStr) -> Option<PluginInstance<'a>> {
        match self.faulty.iter().find(|(info, _)| info.id() == Some(id)) {
            Some((info, create)) => Some(create(host, info)),
            None => self.devices.create_plugin(host, id),
        }
    }
}

struct TracedEntry(PluginFactoryWrapper<Factory>);

impl Entry for TracedEntry {
    fn new(_: Option<&CStr>) -> Result<Self, EntryLoadError> {
        if let Some(file) = std::env::var_os("OVERDAW_TEST_CLAP_INIT_LOG")
            && let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(file)
        {
            let _ = writeln!(log, "{}", std::process::id());
        }
        Ok(Self(PluginFactoryWrapper::new(Factory {
            devices: OverDawFactory::new(),
            faulty: vec![
                Factory::entry::<Crash>(),
                Factory::entry::<Hang>(),
                Factory::entry::<WontOpen>(),
                Factory::entry::<Silent>(),
            ],
        })))
    }

    fn declare_factories<'a>(&'a self, builder: &mut EntryFactories<'a>) {
        builder.register_factory(&self.0);
    }
}

clack_plugin::clack_export_entry!(TracedEntry);
