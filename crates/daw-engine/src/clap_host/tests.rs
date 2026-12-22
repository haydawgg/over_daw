use clack_extensions::audio_ports::AudioPortFlags;
use std::cell::Cell;

use assert_no_alloc::assert_no_alloc;
use clack_extensions::audio_ports::{
    AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts, PluginAudioPortsImpl,
};
use clack_extensions::note_ports::{
    NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts, PluginNotePortsImpl,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_host::events::Match;
use clack_host::events::spaces::CoreEventSpace;
use clack_plugin::clack_entry;
use clack_plugin::plugin::PluginAudioProcessor as ClapPluginAudioProcessor;
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};

use super::*;

#[test]
fn timer_registration_is_per_instance_and_removal_is_exact() {
    let shared = OverDawSharedHandler::default();
    let handler = OverDawMainThreadHandler::new(&shared);
    let other = OverDawMainThreadHandler::new(&shared);
    let first = handler.register_timer(16).unwrap();
    let second = handler.register_timer(32).unwrap();
    assert_ne!(first, second);
    assert!(other.unregister_timer(first).is_err());
    handler.unregister_timer(first).unwrap();
    assert!(handler.unregister_timer(first).is_err());
    assert_eq!(handler.timers.borrow()[0].0, second);
    handler.unregister_timer(second).unwrap();
    assert!(handler.timers.borrow().is_empty());
}

struct TestSynthPlugin;
struct TestSynthMainThread {
    gain: Cell<f32>,
}
struct TestSynthProcessor {
    active_notes: [bool; 128],
    phase: f32,
    sample_rate: f32,
    gain: f32,
}

impl Plugin for TestSynthPlugin {
    type AudioProcessor<'a> = TestSynthProcessor;
    type Shared<'a> = ();
    type MainThread<'a> = TestSynthMainThread;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginNotePorts>()
            .register::<PluginState>()
            .register::<PluginGui>();
    }
}

impl PluginMainThread<'_, ()> for TestSynthMainThread {}

impl PluginAudioPortsImpl for TestSynthMainThread {
    fn count(&self, is_input: bool) -> u32 {
        if is_input { 0 } else { 1 }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if !is_input && index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(1),
                name: b"Main Out",
                channel_count: 2,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
    }
}

impl PluginNotePortsImpl for TestSynthMainThread {
    fn count(&self, is_input: bool) -> u32 {
        if is_input { 1 } else { 0 }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
        if is_input && index == 0 {
            writer.set(&NotePortInfo {
                id: ClapId::new(1),
                name: b"Notes In",
                supported_dialects: NoteDialects::CLAP,
                preferred_dialect: Some(NoteDialect::Clap),
            });
        }
    }
}

impl PluginStateImpl for TestSynthMainThread {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        use std::io::Write;
        output.write_all(&self.gain.get().to_le_bytes())?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        use std::io::Read;
        let mut buf = [0_u8; 4];
        input.read_exact(&mut buf)?;
        self.gain.set(f32::from_le_bytes(buf));
        Ok(())
    }
}

thread_local! {
    /// Editor calls the test synth received, in order (per test thread).
    static GUI_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn gui_log(entry: impl Into<String>) {
    GUI_LOG.with(|log| log.borrow_mut().push(entry.into()));
}

impl clack_extensions::gui::PluginGuiImpl for TestSynthMainThread {
    fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
        configuration.is_floating
    }
    fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
        None
    }
    fn create(&self, configuration: GuiConfiguration) -> Result<(), PluginError> {
        gui_log(format!("create floating={}", configuration.is_floating));
        Ok(())
    }
    fn destroy(&self) {
        gui_log("destroy");
    }
    fn set_scale(&self, _scale: f64) -> Result<(), PluginError> {
        Ok(())
    }
    fn get_size(&self) -> Option<GuiSize> {
        Some(GuiSize {
            width: 320,
            height: 200,
        })
    }
    fn set_size(&self, _size: GuiSize) -> Result<(), PluginError> {
        Ok(())
    }
    fn set_parent(&self, _window: clack_extensions::gui::Window) -> Result<(), PluginError> {
        Err(PluginError::Message("the test editor only floats"))
    }
    fn set_transient(&self, _window: clack_extensions::gui::Window) -> Result<(), PluginError> {
        Ok(())
    }
    fn suggest_title(&self, title: &str) {
        gui_log(format!("title {title}"));
    }
    fn show(&self) -> Result<(), PluginError> {
        gui_log("show");
        Ok(())
    }
    fn hide(&self) -> Result<(), PluginError> {
        gui_log("hide");
        Ok(())
    }
}

impl DefaultPluginFactory for TestSynthPlugin {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::*;
        PluginDescriptor::new("org.overdaw.test.synth", "Test CLAP Synth").with_features([
            INSTRUMENT,
            SYNTHESIZER,
            STEREO,
        ])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestSynthMainThread {
            gain: Cell::new(0.5),
        })
    }
}

impl<'a> ClapPluginAudioProcessor<'a, (), TestSynthMainThread> for TestSynthProcessor {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        main_thread: &TestSynthMainThread,
        _shared: &'a (),
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self {
            active_notes: [false; 128],
            phase: 0.0,
            sample_rate: audio_config.sample_rate as f32,
            gain: main_thread.gain.get(),
        })
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        for event in events.input {
            if let Some(CoreEventSpace::NoteOn(note)) = event.as_core_event() {
                if let Match::Specific(k) = note.key()
                    && let Some(active) = self.active_notes.get_mut(k as usize)
                {
                    *active = true;
                }
            } else if let Some(CoreEventSpace::NoteOff(note)) = event.as_core_event() {
                if let Match::Specific(k) = note.key()
                    && let Some(active) = self.active_notes.get_mut(k as usize)
                {
                    *active = false;
                }
            } else if let Some(CoreEventSpace::NoteChoke(_)) = event.as_core_event() {
                self.active_notes.fill(false);
            }
        }

        let any_active = self.active_notes.iter().any(|&a| a);
        if let Some(mut out) = audio.output_port(0)
            && let Some(mut chs) = out.channels()?.into_f32()
        {
            let frames = chs.frames_count() as usize;
            let left = chs.channel_mut(0).unwrap();
            for sample in &mut left[..frames] {
                *sample = if any_active {
                    self.phase = (self.phase + 440.0 / self.sample_rate).fract();
                    if self.phase < 0.5 {
                        self.gain
                    } else {
                        -self.gain
                    }
                } else {
                    0.0
                };
            }
            if chs.channel_count() > 1 {
                let (mut c0, mut c1) = chs.split_at_mut(1);
                let src = c0.channel_mut(0).unwrap();
                let dst = c1.channel_mut(0).unwrap();
                dst[..frames].copy_from_slice(&src[..frames]);
            }
        }
        Ok(ProcessStatus::Continue)
    }

    fn reset(&mut self) {
        self.active_notes.fill(false);
        self.phase = 0.0;
    }
}

struct TestGainEffectPlugin<const DELAY: usize = 0>;
struct TestGainEffectMainThread<const DELAY: usize>;
struct TestGainEffectProcessor<const DELAY: usize> {
    left: Box<[f32]>,
    right: Box<[f32]>,
    cursor: usize,
}

impl<const DELAY: usize> Plugin for TestGainEffectPlugin<DELAY> {
    type AudioProcessor<'a> = TestGainEffectProcessor<DELAY>;
    type Shared<'a> = ();
    type MainThread<'a> = TestGainEffectMainThread<DELAY>;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginLatency>();
    }
}

impl<const DELAY: usize> PluginMainThread<'_, ()> for TestGainEffectMainThread<DELAY> {}

impl<const DELAY: usize> clack_extensions::latency::PluginLatencyImpl
    for TestGainEffectMainThread<DELAY>
{
    fn get(&self) -> u32 {
        DELAY as u32
    }
}

impl<const DELAY: usize> PluginAudioPortsImpl for TestGainEffectMainThread<DELAY> {
    fn count(&self, _is_input: bool) -> u32 {
        2
    }

    fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index < 2 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(index + 1),
                name: b"Stereo",
                channel_count: 2,
                flags: if index == 0 {
                    AudioPortFlags::IS_MAIN
                } else {
                    AudioPortFlags::empty()
                },
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: Some(ClapId::new(1)),
            });
        }
    }
}

impl<const DELAY: usize> DefaultPluginFactory for TestGainEffectPlugin<DELAY> {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
        let id = if DELAY == 0 {
            "org.overdaw.test.halfgain"
        } else {
            "org.overdaw.test.latency"
        };
        PluginDescriptor::new(id, "Test Half Gain FX").with_features([AUDIO_EFFECT, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestGainEffectMainThread)
    }
}

impl<'a, const DELAY: usize> ClapPluginAudioProcessor<'a, (), TestGainEffectMainThread<DELAY>>
    for TestGainEffectProcessor<DELAY>
{
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &TestGainEffectMainThread<DELAY>,
        _shared: &'a (),
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self {
            left: vec![0.0; DELAY].into_boxed_slice(),
            right: vec![0.0; DELAY].into_boxed_slice(),
            cursor: 0,
        })
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        _events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        assert!(audio.input_port(1).is_some());
        assert!(audio.output_port(1).is_some());
        let mut input_buf = [0.0_f32; 256];
        let mut input_buf_r = [0.0_f32; 256];
        let frames = {
            let in_port = audio.input_port(0).unwrap();
            let in_chs = in_port.channels().unwrap().into_f32().unwrap();
            let n = (in_chs.frames_count() as usize).min(256);
            input_buf[..n].copy_from_slice(&in_chs.channel(0).unwrap()[..n]);
            input_buf_r[..n].copy_from_slice(&in_chs.channel(1).unwrap()[..n]);
            n
        };
        let mut out_port = audio.output_port(0).unwrap();
        let mut out_chs = out_port.channels().unwrap().into_f32().unwrap();
        for (i, sample) in out_chs.channel_mut(0).unwrap()[..frames]
            .iter_mut()
            .enumerate()
        {
            let input = input_buf[i] * 0.5;
            *sample = if DELAY == 0 {
                input
            } else {
                std::mem::replace(&mut self.left[(self.cursor + i) % DELAY], input)
            };
        }
        for (i, sample) in out_chs.channel_mut(1).unwrap()[..frames]
            .iter_mut()
            .enumerate()
        {
            let input = input_buf_r[i] * 0.5;
            *sample = if DELAY == 0 {
                input
            } else {
                std::mem::replace(&mut self.right[(self.cursor + i) % DELAY], input)
            };
        }
        if DELAY != 0 {
            self.cursor = (self.cursor + frames) % DELAY;
        }
        Ok(ProcessStatus::Continue)
    }
}

/// Effect whose `process` always returns Err (after starting fine):
/// proves the host latches mid-render process failures instead of
/// silently passing audio through.
struct TestFailingEffectPlugin;
struct TestFailingEffectMainThread;
struct TestFailingEffectProcessor;

impl Plugin for TestFailingEffectPlugin {
    type AudioProcessor<'a> = TestFailingEffectProcessor;
    type Shared<'a> = ();
    type MainThread<'a> = TestFailingEffectMainThread;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        let _ = builder;
    }
}

impl PluginMainThread<'_, ()> for TestFailingEffectMainThread {}

impl DefaultPluginFactory for TestFailingEffectPlugin {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
        PluginDescriptor::new("org.overdaw.test.failing", "Test Failing FX")
            .with_features([AUDIO_EFFECT, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestFailingEffectMainThread)
    }
}

impl<'a> ClapPluginAudioProcessor<'a, (), TestFailingEffectMainThread>
    for TestFailingEffectProcessor
{
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &TestFailingEffectMainThread,
        _shared: &'a (),
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self)
    }

    fn process(
        &mut self,
        _process: Process,
        _audio: Audio,
        _events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        Err(PluginError::Message("simulated process failure"))
    }
}

/// Pass-through effect with one `CHANNELS`-channel main port whose CLAP
/// `tail` extension reports a raw `u32::MAX` (CLAP's "infinite tail").
struct TestPassThroughPlugin<const CHANNELS: u32>;
struct TestPassThroughMainThread<const CHANNELS: u32>;
struct TestPassThroughProcessor<const CHANNELS: u32>;

impl<const CHANNELS: u32> Plugin for TestPassThroughPlugin<CHANNELS> {
    type AudioProcessor<'a> = TestPassThroughProcessor<CHANNELS>;
    type Shared<'a> = ();
    type MainThread<'a> = TestPassThroughMainThread<CHANNELS>;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginTail>();
    }
}

impl<const CHANNELS: u32> PluginMainThread<'_, ()> for TestPassThroughMainThread<CHANNELS> {}

impl<const CHANNELS: u32> PluginAudioPortsImpl for TestPassThroughMainThread<CHANNELS> {
    fn count(&self, _is_input: bool) -> u32 {
        1
    }

    fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(1),
                name: b"Main",
                channel_count: CHANNELS,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(if CHANNELS == 1 {
                    AudioPortType::MONO
                } else {
                    AudioPortType::STEREO
                }),
                in_place_pair: None,
            });
        }
    }
}

impl<const CHANNELS: u32> clack_extensions::tail::PluginTailImpl
    for TestPassThroughProcessor<CHANNELS>
{
    fn get(&self) -> TailLength {
        TailLength::from_raw(u32::MAX)
    }
}

impl<const CHANNELS: u32> DefaultPluginFactory for TestPassThroughPlugin<CHANNELS> {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
        PluginDescriptor::new("org.overdaw.test.pass-through", "Test Pass-Through")
            .with_features([AUDIO_EFFECT, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestPassThroughMainThread)
    }
}

impl<'a, const CHANNELS: u32> ClapPluginAudioProcessor<'a, (), TestPassThroughMainThread<CHANNELS>>
    for TestPassThroughProcessor<CHANNELS>
{
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &TestPassThroughMainThread<CHANNELS>,
        _shared: &'a (),
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self)
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        _events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        let mut input = [[0.0_f32; 256]; 2];
        let frames = {
            let port = audio.input_port(0).unwrap();
            let channels = port.channels().unwrap().into_f32().unwrap();
            let n = (channels.frames_count() as usize).min(256);
            for (index, buffer) in input.iter_mut().enumerate().take(CHANNELS as usize) {
                buffer[..n].copy_from_slice(&channels.channel(index as u32).unwrap()[..n]);
            }
            n
        };
        let mut port = audio.output_port(0).unwrap();
        let mut channels = port.channels().unwrap().into_f32().unwrap();
        for (index, buffer) in input.iter().enumerate().take(CHANNELS as usize) {
            channels.channel_mut(index as u32).unwrap()[..frames]
                .copy_from_slice(&buffer[..frames]);
        }
        Ok(ProcessStatus::Continue)
    }
}

static INFINITE_TAIL_ENTRY: EntryDescriptor =
    clack_entry!(SinglePluginEntry<TestPassThroughPlugin<2>>);
static MONO_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestPassThroughPlugin<1>>);

pub(crate) fn load_infinite_tail_entry() -> PluginEntry {
    unsafe { PluginEntry::load_from_raw(&INFINITE_TAIL_ENTRY, c"/virtual/infinite-tail.clap") }
        .unwrap()
}

#[test]
fn mono_main_input_hears_both_channels() {
    let entry = unsafe { PluginEntry::load_from_raw(&MONO_ENTRY, c"/virtual/mono.clap") }.unwrap();
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/mono.clap",
        "org.overdaw.test.pass-through",
        "Test Pass-Through",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    // Hard-right input must still reach a mono plug-in.
    let (in_l, in_r) = (vec![0.0_f32; 64], vec![0.8_f32; 64]);
    let (mut out_l, mut out_r) = (vec![0.0; 64], vec![0.0; 64]);
    node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 64, None);
    assert!(
        out_l.iter().chain(&out_r).all(|s| (*s - 0.4).abs() < 1e-6),
        "{out_l:?}"
    );
    loaded.deactivate_node(node);
}

/// Effect whose stereo signal is split across two unflagged mono ports in each
/// direction; it swaps left and right so a wrong port map is audible.
struct TestSplitStereoPlugin;
struct TestSplitStereoMainThread;
struct TestSplitStereoProcessor;

impl Plugin for TestSplitStereoPlugin {
    type AudioProcessor<'a> = TestSplitStereoProcessor;
    type Shared<'a> = ();
    type MainThread<'a> = TestSplitStereoMainThread;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        builder.register::<PluginAudioPorts>();
    }
}

impl PluginMainThread<'_, ()> for TestSplitStereoMainThread {}

impl PluginAudioPortsImpl for TestSplitStereoMainThread {
    fn count(&self, _is_input: bool) -> u32 {
        2
    }

    fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index < 2 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(index + 1),
                name: if index == 0 { b"Left" } else { b"Right" },
                channel_count: 1,
                flags: AudioPortFlags::empty(),
                port_type: Some(AudioPortType::MONO),
                in_place_pair: None,
            });
        }
    }
}

impl DefaultPluginFactory for TestSplitStereoPlugin {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
        PluginDescriptor::new("org.overdaw.test.split-stereo", "Test Split Stereo")
            .with_features([AUDIO_EFFECT, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestSplitStereoMainThread)
    }
}

impl<'a> ClapPluginAudioProcessor<'a, (), TestSplitStereoMainThread> for TestSplitStereoProcessor {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &TestSplitStereoMainThread,
        _shared: &'a (),
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self)
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        _events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        let mut input = [[0.0_f32; 256]; 2];
        let mut frames = 0;
        for (port, buffer) in input.iter_mut().enumerate() {
            let port = audio.input_port(port).unwrap();
            let channels = port.channels().unwrap().into_f32().unwrap();
            frames = (channels.frames_count() as usize).min(256);
            buffer[..frames].copy_from_slice(&channels.channel(0).unwrap()[..frames]);
        }
        for (port, buffer) in input.iter().rev().enumerate() {
            let mut port = audio.output_port(port).unwrap();
            let mut channels = port.channels().unwrap().into_f32().unwrap();
            channels.channel_mut(0).unwrap()[..frames].copy_from_slice(&buffer[..frames]);
        }
        Ok(ProcessStatus::Continue)
    }
}

static SPLIT_STEREO_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestSplitStereoPlugin>);

#[test]
fn stereo_split_across_two_mono_ports_keeps_both_channels() {
    let entry =
        unsafe { PluginEntry::load_from_raw(&SPLIT_STEREO_ENTRY, c"/virtual/split.clap") }.unwrap();
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/split.clap",
        "org.overdaw.test.split-stereo",
        "Test Split Stereo",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    // The second port is the right channel, not a sidechain.
    assert!(!node.has_sidechain());
    let (in_l, in_r) = (vec![0.25_f32; 64], vec![-0.5_f32; 64]);
    let (mut out_l, mut out_r) = (vec![0.0; 64], vec![0.0; 64]);
    node.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 64, None);
    // The plug-in swaps its ports, so a correct map hears the swap.
    assert!(out_l.iter().all(|s| *s == -0.5), "{out_l:?}");
    assert!(out_r.iter().all(|s| *s == 0.25), "{out_r:?}");
    loaded.deactivate_node(node);
}

#[test]
fn port_map_honours_the_main_flag() {
    // Flagged mono main plus a mono aux: aux is the sidechain, not the right channel.
    let flagged = PortMap::of(&[(1, true), (1, false)], true);
    assert_eq!(
        flagged,
        PortMap {
            main: Some(0),
            right: None,
            sidechain: Some(1)
        }
    );
    // A main port that is not first is still the main port.
    let late_main = PortMap::of(&[(2, false), (2, true)], true);
    assert_eq!(late_main.main, Some(1));
    assert_eq!(late_main.sidechain, Some(0));
    // Outputs never get a sidechain; instruments have no main input.
    assert_eq!(PortMap::of(&[(2, true), (2, false)], false).sidechain, None);
    assert_eq!(PortMap::of(&[], true), PortMap::default());
}

/// Effect with one writable parameter (id 7, 0..=10, default 1), one read-only
/// parameter (id 8) and no CLAP `state` extension.
struct TestStatelessPlugin;
struct TestStatelessMainThread {
    value: Cell<f64>,
}
struct TestStatelessProcessor;

impl Plugin for TestStatelessPlugin {
    type AudioProcessor<'a> = TestStatelessProcessor;
    type Shared<'a> = ();
    type MainThread<'a> = TestStatelessMainThread;

    fn declare_extensions(
        builder: &mut PluginExtensions<Self>,
        _shared: Option<&Self::Shared<'_>>,
    ) {
        builder
            .register::<PluginAudioPorts>()
            .register::<clack_extensions::params::PluginParams>();
    }
}

impl PluginMainThread<'_, ()> for TestStatelessMainThread {}

impl PluginAudioPortsImpl for TestStatelessMainThread {
    fn count(&self, _is_input: bool) -> u32 {
        1
    }

    fn get(&self, index: u32, _is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(1),
                name: b"Main",
                channel_count: 2,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
    }
}

impl clack_extensions::params::PluginMainThreadParams for TestStatelessMainThread {
    fn count(&self) -> u32 {
        2
    }

    fn get_info(&self, param_index: u32, info: &mut clack_extensions::params::ParamInfoWriter) {
        let (id, flags, name) = match param_index {
            0 => (7, ParamInfoFlags::IS_AUTOMATABLE, b"Amount".as_slice()),
            1 => (8, ParamInfoFlags::IS_READONLY, b"Meter".as_slice()),
            _ => return,
        };
        info.set(&clack_extensions::params::ParamInfo {
            id: ClapId::new(id),
            flags,
            cookie: Default::default(),
            name,
            module: b"",
            min_value: 0.0,
            max_value: 10.0,
            default_value: 1.0,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        match param_id.get() {
            7 => Some(self.value.get()),
            8 => Some(3.0),
            _ => None,
        }
    }

    fn value_to_text(
        &self,
        _param_id: ClapId,
        value: f64,
        writer: &mut clack_extensions::params::ParamDisplayWriter,
    ) -> core::fmt::Result {
        use core::fmt::Write as _;
        write!(writer, "{value}")
    }

    fn text_to_value(&self, _param_id: ClapId, text: &std::ffi::CStr) -> Option<f64> {
        text.to_str().ok()?.parse().ok()
    }

    fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
        for event in input {
            if let Some(CoreEventSpace::ParamValue(change)) = event.as_core_event()
                && change.param_id().map(ClapId::get) == Some(7)
            {
                self.value.set(change.value().clamp(0.0, 10.0));
            }
        }
    }
}

impl clack_extensions::params::PluginAudioProcessorParams for TestStatelessProcessor {
    fn flush(&mut self, _input: &InputEvents, _output: &mut OutputEvents) {}
}

impl DefaultPluginFactory for TestStatelessPlugin {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{AUDIO_EFFECT, STEREO};
        PluginDescriptor::new("org.overdaw.test.stateless", "Test Stateless")
            .with_features([AUDIO_EFFECT, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        _shared: &'a Self::Shared<'a>,
    ) -> Result<Self::MainThread<'a>, PluginError> {
        Ok(TestStatelessMainThread {
            value: Cell::new(1.0),
        })
    }
}

impl<'a> ClapPluginAudioProcessor<'a, (), TestStatelessMainThread> for TestStatelessProcessor {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &TestStatelessMainThread,
        _shared: &'a (),
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Self)
    }

    fn process(
        &mut self,
        _process: Process,
        _audio: Audio,
        _events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        Ok(ProcessStatus::Continue)
    }
}

static STATELESS_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestStatelessPlugin>);

#[test]
fn stateless_plugins_keep_parameter_values_through_a_snapshot() {
    let entry = unsafe { PluginEntry::load_from_raw(&STATELESS_ENTRY, c"/virtual/stateless.clap") }
        .unwrap();
    let load = |state: Option<&[u8]>| {
        LoadedClapPlugin::load_from_entry(
            &entry,
            "/virtual/stateless.clap",
            "org.overdaw.test.stateless",
            "Test Stateless",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            state,
        )
        .unwrap()
    };
    let value_of = |loaded: &mut LoadedClapPlugin| {
        loaded
            .list_params()
            .into_iter()
            .find(|param| param.id == 7)
            .unwrap()
            .value
    };

    let (mut fresh, node) = load(None);
    let defaults = fresh.save_state().unwrap();
    assert!(defaults.starts_with(PARAM_SNAPSHOT_MAGIC), "{defaults:?}");
    // Only the writable parameter is captured.
    assert_eq!(parse_param_snapshot(&defaults), Some(vec![(7, 1.0)]));
    // An active instance cannot take the snapshot; the caller reloads instead.
    let edited = [
        PARAM_SNAPSHOT_MAGIC.as_slice(),
        &1_u32.to_le_bytes(),
        &7_u32.to_le_bytes(),
        &4.5_f64.to_le_bytes(),
    ]
    .concat();
    assert!(fresh.load_state(&edited).is_err());
    fresh.deactivate_node(node);

    let (mut reloaded, node) = load(Some(&edited));
    assert_eq!(value_of(&mut reloaded), 4.5);
    assert_eq!(reloaded.save_state().unwrap(), edited);
    reloaded.deactivate_node(node);

    // Truncated or foreign blobs are ignored, not misread.
    assert_eq!(parse_param_snapshot(&edited[..edited.len() - 1]), None);
    let (mut ignored, node) = load(Some(b"not a snapshot"));
    assert_eq!(value_of(&mut ignored), 1.0);
    ignored.deactivate_node(node);
}

#[test]
fn builtin_delay_and_reverb_report_tails_through_clap() {
    for (id, name) in [
        ("org.overdaw.delay", "OverDAW Delay"),
        ("org.overdaw.reverb", "OverDAW Reverb"),
    ] {
        let (mut loaded, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            id,
            name,
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        let tail = loaded.tail_frames();
        assert!(tail > 0, "{id} reports a tail through CLAP");
        assert!(tail < CLAP_INFINITE_TAIL, "{id} tail is finite");
        assert_eq!(node.tail_frames(), tail);
        loaded.deactivate_node(node);
    }
    let (mut loaded, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.eq",
        "OverDAW EQ",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    assert_eq!(loaded.tail_frames(), 0, "EQ has no tail");
    loaded.deactivate_node(node);
}

#[test]
fn huge_or_non_finite_input_cannot_poison_builtin_effects() {
    for (id, name) in [
        ("org.overdaw.reverb", "OverDAW Reverb"),
        ("org.overdaw.chorus", "OverDAW Chorus"),
        ("org.overdaw.compressor", "OverDAW Compressor"),
        ("org.overdaw.delay", "OverDAW Delay"),
    ] {
        let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            id,
            name,
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        // A sustained burst of huge finite samples (as a misbehaving
        // upstream plug-in might emit), plus Inf/NaN.
        let mut burst = vec![3e38_f32; 256];
        burst[4] = f32::INFINITY;
        burst[5] = f32::NAN;
        let (mut out_l, mut out_r) = (vec![0.0; 256], vec![0.0; 256]);
        for _ in 0..40 {
            node.process_block(&burst, &burst, &mut out_l, &mut out_r, 256, None);
        }
        // Then ordinary audio: every output stays finite and bounded.
        let steady = vec![0.25_f32; 256];
        for _ in 0..190 {
            node.process_block(&steady, &steady, &mut out_l, &mut out_r, 256, None);
            assert!(
                out_l
                    .iter()
                    .chain(&out_r)
                    .all(|s| s.is_finite() && s.abs() <= 16.0),
                "{id} output poisoned"
            );
        }
        assert!(
            out_l.iter().any(|s| s.abs() > 1e-4),
            "{id} recovers to audible output"
        );
        loaded.deactivate_node(node);
    }
}

#[test]
fn failed_start_processing_drops_the_nodes_latency() {
    let entry = load_latency_entry();
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/latency.clap",
        "org.overdaw.test.latency",
        "Test Delay",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    assert_eq!(node.latency(), 37);
    assert!(!node.processing_failed());
    // What `process_block` latches when the plug-in refuses to start.
    node.start_failed = true;
    assert!(node.processing_failed());
    assert_eq!(node.latency(), 0, "no compensation for a dead plug-in");
    // The rack reports it per slot for the device card (bit n+1 =
    // insert n), and only while it is failing.
    node.start_failed = true;
    let mut slot = ClapTrackSlot {
        track_id: 7,
        instrument: None,
        effects: Default::default(),
        sidechain_sources: [0; MAX_TRACK_EFFECTS],
    };
    slot.effects[1] = Some(node);
    assert_eq!(slot.failed_mask(), 1 << 2);
    let mut node = slot.effects[1].take().unwrap();
    node.start_failed = false;
    slot.effects[1] = Some(node);
    assert_eq!(slot.failed_mask(), 0);
    let node = slot.effects[1].take().unwrap();
    loaded.deactivate_node(node);
}

#[test]
fn process_error_is_latched_as_processing_failed() {
    let entry = load_failing_entry();
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/failing.clap",
        "org.overdaw.test.failing",
        "Test Failing FX",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    assert!(!node.processing_failed());
    let mut out_l = [0.0_f32; 32];
    let mut out_r = [0.0_f32; 32];
    node.process_block(&[0.25; 32], &[0.25; 32], &mut out_l, &mut out_r, 32, None);
    assert!(
        node.processing_failed(),
        "a process() Err must latch like a start_processing failure"
    );
    // Effects pass audio through on failure (status_ok == false).
    assert_eq!(out_l, [0.25; 32]);
    loaded.deactivate_node(node);

    // A bypassed failing plug-in never processes, so it never latches
    // (and offline export must not fail on it).
    let entry = load_failing_entry();
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/failing.clap",
        "org.overdaw.test.failing",
        "Test Failing FX",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    node.set_bypassed(true);
    node.process_block(&[0.25; 32], &[0.25; 32], &mut out_l, &mut out_r, 32, None);
    assert!(
        !node.processing_failed(),
        "bypassed plug-ins do not process"
    );
    loaded.deactivate_node(node);
}

/// Paces an isolated-node test: waits until the child host has
/// completed `quanta` submitted 256-frame quanta. Without this, a
/// tight feeding loop outruns the host thread and the transport
/// misses every playback deadline (all-silence), failing even a
/// correct implementation — the in-process transport tests pace
/// the same way (`wait_for_host` in `plugin_isolation`).
pub(crate) fn wait_for_iso_quanta(iso: &ClapAudioNode, quanta: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let backend = iso.isolated.as_ref().expect("isolated backend");
    while backend.host_blocks() < quanta {
        assert!(
            std::time::Instant::now() < deadline,
            "child host did not complete quantum {quanta} (crashed={})",
            backend.crashed()
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn isolated_edits_reopen_in_native_and_child_instances_after_exit() {
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let id = "org.overdaw.compressor";
    let role = ClapPluginRole::Effect(0);
    let mount = |state: &[u8], isolated: bool| {
        let (loaded, mut node) =
            LoadedClapPlugin::load_from_path(path, id, "", role, 48_000, 256, Some(state)).unwrap();
        if isolated {
            node.isolate(path, 48_000, Some(state.to_vec())).unwrap();
        }
        (loaded, node)
    };
    let preset = &factory_presets(id)[0].state_blob;
    let (mut loaded, mut node) = mount(preset, true);
    assert!(!loaded.has_editor());
    assert!(loaded.open_editor("Isolated").is_err());
    let before = loaded.save_state().unwrap();
    let param = loaded.list_params()[0].clone();
    let value = if param.value == param.min_value {
        param.max_value
    } else {
        param.min_value
    };
    node.queue_param_value(param.id, value);
    let mut left = [0.0; 256];
    let mut right = [0.0; 256];
    node.process_block(&[0.2; 128], &[0.3; 128], &mut left, &mut right, 128, None);
    // A half-filled quantum has not reached the child yet.
    assert!(loaded.save_state_if_dirty().is_none());
    assert!(loaded.save_state_clearing_dirty().is_err());
    node.process_block(&[0.2; 128], &[0.3; 128], &mut left, &mut right, 128, None);
    wait_for_iso_quanta(&node, 1);
    let saved = loaded.save_state_if_dirty().unwrap().unwrap();
    assert_ne!(before, saved);
    assert_eq!(loaded.list_params()[0].value, value);
    assert!(
        loaded.load_state(preset).is_err(),
        "must remount both halves"
    );

    // Persist the captured audio state through a real project copy and
    // reopen. Both instances must start from the same edited sound.
    let mut project = daw_core::Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0]
        .clap_effects
        .push(daw_core::ClapPluginConfig {
            plugin_id: id.into(),
            bundle_path: BUILTIN_BUNDLE_PATH.into(),
            isolated: true,
            state_blob: saved.clone().into(),
            ..Default::default()
        });
    let copy = project.duplicate_track(track).unwrap();
    project.track_mut(copy).unwrap().clap_effects[0].isolated = false;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("isolated.overdaw.json");
    project.save_to_file(&file).unwrap();
    let reopened = daw_core::Project::load_from_file(&file).unwrap();
    let restore = |tid| {
        let cfg = &reopened.track(tid).unwrap().clap_effects[0];
        mount(&cfg.state_blob, cfg.isolated)
    };
    let (mut duplicate, mut native) = restore(copy);
    assert!(!native.is_isolated());
    assert_eq!(duplicate.list_params()[0].value, value);
    node.isolated.as_ref().unwrap().simulate_exit();
    assert!(loaded.save_state().is_err());
    assert!(loaded.child_exited());
    node.process_block(&[0.2; 256], &[0.3; 256], &mut left, &mut right, 256, None);
    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(11, role, Some(node)).unwrap();
    rack.swap_node(22, role, Some(native)).unwrap();
    assert_eq!(rack.first_failed_plugin(), Some((11, id.to_owned())));
    assert_eq!(rack.failed_mask(11), 2);
    assert_eq!(rack.failed_mask(22), 0);
    let (mut recovered, mut replacement) = restore(track);
    assert!(replacement.is_isolated());
    assert_eq!(recovered.save_state().unwrap(), saved);
    loaded.deactivate_node(rack.swap_node(11, role, None).unwrap().unwrap());
    native = rack.swap_node(22, role, None).unwrap().unwrap();
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    for block in 1..=8 {
        for (processor, output) in [
            (&mut native, &mut expected),
            (&mut replacement, &mut actual),
        ] {
            processor.process_block(&[0.2; 256], &[-0.3; 256], &mut left, &mut right, 256, None);
            output.extend_from_slice(&left);
            output.extend_from_slice(&right);
        }
        wait_for_iso_quanta(&replacement, block);
    }
    assert!(expected.iter().any(|sample| sample.abs() > 0.001));
    assert_eq!(&actual[1024..], &expected[..expected.len() - 1024]);
    // Bypassing must keep the dry signal and still deliver edits to
    // the child. The separate native instance keeps its own value.
    replacement.set_bypassed(true);
    replacement.queue_param_value(param.id, param.value);
    replacement.process_block(&[0.1; 256], &[-0.1; 256], &mut left, &mut right, 256, None);
    wait_for_iso_quanta(&replacement, 9);
    assert_eq!(left, [0.1; 256]);
    assert_eq!(right, [-0.1; 256]);
    assert_eq!(recovered.save_state().unwrap(), before);
    assert_eq!(duplicate.save_state().unwrap(), saved);
    duplicate.deactivate_node(native);
    recovered.deactivate_node(replacement);
}

#[test]
fn isolated_node_matches_direct_and_survives_child_kill() {
    use crate::MAX_BLOCK_FRAMES;
    use std::path::Path;

    let load = || {
        LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.chorus",
            "OverDAW Chorus",
            ClapPluginRole::Effect(0),
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap()
    };
    let (loaded_direct, mut direct) = load();
    let (loaded_iso, mut iso) = load();
    // Mandatory, not skippable: CI builds `overdaw-plugin-host`
    // before the test suite. A missing/unusable host binary must
    // fail loudly here instead of letting the isolation path rot
    // behind a silent skip (which is how the stereo bugs this test
    // catches shipped).
    iso.isolate(Path::new(BUILTIN_BUNDLE_PATH), 48_000, None)
        .expect(
            "isolation e2e requires the overdaw-plugin-host binary \
                     (cargo build -p daw-engine --bin overdaw-plugin-host)",
        );
    assert!(iso.is_isolated());
    assert_eq!(
        iso.latency(),
        direct.latency() + 512,
        "isolated latency = plug-in latency + 2 quanta of 256"
    );

    // Deterministic stereo noise through identical 64-frame blocks.
    let mut state = 0x1234_5678_u32;
    let mut next = move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((state >> 8) as f32 / (1 << 24) as f32) * 0.5 - 0.25
    };
    let blocks = 200_usize;
    let mut direct_out = Vec::new();
    let mut iso_out = Vec::new();
    for blk in 0..blocks {
        let mut in_l = [0.0_f32; 64];
        let mut in_r = [0.0_f32; 64];
        for i in 0..64 {
            let sample = next();
            in_l[i] = sample;
            in_r[i] = -sample;
        }
        let (mut dl, mut dr) = (in_l, in_r);
        direct.process_block(&in_l, &in_r, &mut dl, &mut dr, 64, None);
        direct_out.extend_from_slice(&dl);
        direct_out.extend_from_slice(&dr);
        let (mut il, mut ir) = (in_l, in_r);
        iso.process_block(&in_l, &in_r, &mut il, &mut ir, 64, None);
        iso_out.extend_from_slice(&il);
        iso_out.extend_from_slice(&ir);
        // Every 4 blocks completes one submitted 256-frame quantum;
        // let the child finish it before its playback deadline.
        if blk % 4 == 3 {
            wait_for_iso_quanta(&iso, (blk / 4 + 1) as u64);
        }
    }
    // Interleaved streams: isolated output equals direct output
    // delayed by the 512-frame transport latency.
    let delayed = 512 * 2;
    let mut max_diff = 0.0_f32;
    for i in delayed..direct_out.len().min(iso_out.len()) {
        max_diff = max_diff.max((iso_out[i] - direct_out[i - delayed]).abs());
    }
    assert!(
        max_diff < 1e-4,
        "isolated render diverges from direct by {max_diff}"
    );

    // Kill the actual child without setting the parent's crash flag.
    assert!(!iso.processing_failed());
    iso.isolated.as_ref().expect("backend").simulate_exit();
    let mut out_l = [0.5_f32; 64];
    let mut out_r = [0.5_f32; 64];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !iso.processing_failed() {
        assert!(
            std::time::Instant::now() < deadline,
            "child exit went undetected"
        );
        iso.process_block(&[0.25; 64], &[-0.25; 64], &mut out_l, &mut out_r, 64, None);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // One more block after failure detection exercises the dry-passthrough fallback.
    iso.process_block(&[0.25; 64], &[-0.25; 64], &mut out_l, &mut out_r, 64, None);
    assert_eq!(out_l, [0.25; 64]);
    assert_eq!(out_r, [-0.25; 64]);
    assert_eq!(iso.latency(), 0);
    assert!(loaded_iso.child_exited());
    let mut loaded_iso = loaded_iso;
    assert!(loaded_iso.save_state().is_err());
    assert!(!direct.processing_failed());
    drop(iso);
    drop(direct);
    drop(loaded_iso);
    drop(loaded_direct);
}

#[test]
fn isolated_instrument_produces_audio_and_matches_direct() {
    // Instruments have no audio input port: the isolated path used to
    // bail out (`in_map.main == None`) and stay silent. Feed silence,
    // trigger one sequenced note (its note ID must reach the child),
    // and require the same render as the direct node, delayed by the
    // 512-frame transport latency.
    use crate::MAX_BLOCK_FRAMES;
    use std::path::Path;

    let load = || {
        LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            "org.overdaw.fm-keys",
            "",
            ClapPluginRole::Instrument,
            48_000,
            MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap()
    };
    let (loaded_direct, mut direct) = load();
    let (loaded_iso, mut iso) = load();
    iso.isolate(Path::new(BUILTIN_BUNDLE_PATH), 48_000, None)
        .expect(
            "isolation e2e requires the overdaw-plugin-host binary \
                     (cargo build -p daw-engine --bin overdaw-plugin-host)",
        );

    direct.queue_note_on(0, 60, 100, None, Some(7));
    iso.queue_note_on(0, 60, 100, None, Some(7));
    let mut direct_out = Vec::new();
    let mut iso_out = Vec::new();
    for blk in 0..200 {
        let (mut dl, mut dr) = ([0.0_f32; 64], [0.0_f32; 64]);
        direct.process_block(&[0.0; 64], &[0.0; 64], &mut dl, &mut dr, 64, None);
        direct_out.extend_from_slice(&dl);
        direct_out.extend_from_slice(&dr);
        let (mut il, mut ir) = ([0.0_f32; 64], [0.0_f32; 64]);
        iso.process_block(&[0.0; 64], &[0.0; 64], &mut il, &mut ir, 64, None);
        iso_out.extend_from_slice(&il);
        iso_out.extend_from_slice(&ir);
        if blk % 4 == 3 {
            wait_for_iso_quanta(&iso, (blk / 4 + 1) as u64);
        }
    }
    assert!(
        direct_out.iter().any(|s| s.abs() > 1e-3),
        "direct instrument render must be audible (test premise)"
    );
    let delayed = 512 * 2;
    let mut max_diff = 0.0_f32;
    for i in delayed..direct_out.len().min(iso_out.len()) {
        max_diff = max_diff.max((iso_out[i] - direct_out[i - delayed]).abs());
    }
    assert!(
        max_diff < 1e-4,
        "isolated instrument diverges from direct by {max_diff}"
    );
    assert!(
        iso_out[delayed..].iter().any(|s| s.abs() > 1e-3),
        "isolated instrument must actually sound, not just match silence"
    );
    drop(iso);
    drop(direct);
    drop(loaded_iso);
    drop(loaded_direct);
}

#[test]
fn infinite_plugin_tail_is_normalized_to_the_clap_sentinel() {
    let entry = load_infinite_tail_entry();
    let (mut loaded, node) = LoadedClapPlugin::load_from_entry(
        &entry,
        "/virtual/infinite-tail.clap",
        "org.overdaw.test.pass-through",
        "Test Pass-Through",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    assert_eq!(loaded.tail_frames(), CLAP_INFINITE_TAIL);
    loaded.deactivate_node(node);
}

static FAILING_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestFailingEffectPlugin>);
static SYNTH_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestSynthPlugin>);
static EFFECT_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestGainEffectPlugin>);
static LATENCY_ENTRY: EntryDescriptor = clack_entry!(SinglePluginEntry<TestGainEffectPlugin<37>>);

// 10_000 frames per plug-in: under the per-plug-in cap (32_768) but a
// full chain of them exceeds MAX_CHAIN_LATENCY and must clamp.
static LONG_LATENCY_ENTRY: EntryDescriptor =
    clack_entry!(SinglePluginEntry<TestGainEffectPlugin<10_000>>);

pub(crate) fn load_long_latency_entry() -> PluginEntry {
    unsafe { PluginEntry::load_from_raw(&LONG_LATENCY_ENTRY, c"/virtual/long-latency.clap") }
        .unwrap()
}

pub(crate) fn load_latency_entry() -> PluginEntry {
    unsafe { PluginEntry::load_from_raw(&LATENCY_ENTRY, c"/virtual/latency.clap") }.unwrap()
}

pub(crate) fn load_failing_entry() -> PluginEntry {
    unsafe { PluginEntry::load_from_raw(&FAILING_ENTRY, c"/virtual/failing.clap") }.unwrap()
}

pub(crate) fn load_test_entries() -> (PluginEntry, PluginEntry) {
    let synth_entry =
        unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
    let fx_entry =
        unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
    (synth_entry, fx_entry)
}

#[test]
fn default_search_paths_are_non_empty_and_missing_dirs_scan_cleanly() {
    let paths = default_clap_search_paths();
    assert!(!paths.is_empty());

    let missing = [PathBuf::from("nonexistent_clap_folder_xyz_12345")];
    assert!(scan_clap_plugins_in(&missing).is_empty());
}

#[cfg(unix)]
#[test]
fn scanner_accepts_bundles_symlinked_into_a_search_folder() {
    let base = std::env::temp_dir().join(format!("overdaw_symlink_{}", std::process::id()));
    let root = base.join("clap");
    let store = base.join("store");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("Real.clap"), b"not a real library").unwrap();
    std::os::unix::fs::symlink(store.join("Real.clap"), root.join("Linked.clap")).unwrap();
    // A `..` path out of the root is still outside it.
    let escaping = root.join("..").join("store").join("Real.clap");

    let found = clap_bundle_paths(std::slice::from_ref(&root));
    let inside = is_inside_search_paths(
        &lexically_normalized(&escaping).unwrap(),
        std::slice::from_ref(&root),
    );
    fs::remove_dir_all(&base).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].ends_with("Linked.clap"), "{found:?}");
    assert!(!inside);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn scanner_looks_inside_folders_named_like_bundles() {
    let root = std::env::temp_dir().join(format!("overdaw_scan_{}", std::process::id()));
    let folder = root.join("Cardinal.clap");
    fs::create_dir_all(folder.join("resources")).unwrap();
    for name in ["CardinalSynth.clap", "CardinalFX.clap"] {
        fs::write(folder.join(name), b"not a real library").unwrap();
    }
    let found: Vec<_> = clap_bundle_paths(std::slice::from_ref(&root))
        .into_iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(found, ["CardinalFX.clap", "CardinalSynth.clap"]);
}

#[test]
fn transport_carries_quarter_note_tempo_loop_and_meter_while_paused() {
    use daw_core::{LoopRegion, TempoMap, TempoPoint};

    let map = TempoMap::new(
        120.0,
        &[TempoPoint {
            tick: 1_920,
            bpm: 60.0,
        }],
    );
    let ctx = AudioRenderContext {
        loop_wrapped: false,
        start_sample: 144_000,
        playing: false,
        loop_region: LoopRegion {
            enabled: true,
            start_tick: 960,
            end_tick: 5_760,
        },
        tempo_map: &map,
        sample_rate: 48_000,
    };
    let event = transport_event(
        ctx,
        &SignatureMap::new(
            daw_core::TimeSignature {
                numerator: 3,
                denominator: 4,
            },
            &[],
        ),
    );
    assert!(event.flags.contains(
        TransportFlags::IS_LOOP_ACTIVE
            | TransportFlags::HAS_TEMPO
            | TransportFlags::HAS_TIME_SIGNATURE
    ));
    assert!(!event.flags.contains(TransportFlags::IS_PLAYING));
    assert_eq!(event.tempo, 60.0);
    assert_eq!(event.song_pos_beats, BeatTime::from_float(4.0));
    assert_eq!(event.song_pos_seconds, SecondsTime::from_float(3.0));
    assert_eq!(event.loop_start_beats, BeatTime::from_float(1.0));
    assert_eq!(event.loop_start_seconds, SecondsTime::from_float(0.5));
    assert_eq!(event.loop_end_beats, BeatTime::from_float(6.0));
    assert_eq!(event.loop_end_seconds, SecondsTime::from_float(5.0));
    assert_eq!(event.bar_start, BeatTime::from_float(3.0));
    assert_eq!(event.bar_number, 1);
    for t in [None, Some(event)] {
        let mut bytes = Vec::new();
        crate::child_host::write_transport(&mut bytes, t).unwrap();
        assert_eq!(
            crate::child_host::read_transport(&mut &bytes[..]).unwrap(),
            t
        );
    }
    assert_eq!(
        crate::plugin_isolation::advance_transport(event, 96000, 48000),
        event
    );
    let mut playing = event;
    playing.flags.insert(TransportFlags::IS_PLAYING);
    let next = crate::plugin_isolation::advance_transport(playing, 96000, 48000);
    assert_eq!(next.bar_number, 2);
    assert_eq!(next.song_pos_beats, BeatTime::from_float(6.0));
    assert_eq!(next.song_pos_seconds, SecondsTime::from_float(5.0));
}

#[test]
fn closing_a_plugin_editor_forces_a_state_snapshot() {
    let (synth_entry, _) = load_test_entries();
    let (mut synth, _node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    synth.open_editor("Snapshot Me").unwrap();
    synth.close_editor();
    assert!(
        synth
            .save_state_if_dirty()
            .is_some_and(|saved| saved.is_ok()),
        "closing the native editor must snapshot silently edited state"
    );
}

#[test]
fn plugin_editor_window_opens_closes_and_is_destroyed_with_the_plugin() {
    GUI_LOG.with(|log| log.borrow_mut().clear());
    let take_log = || GUI_LOG.with(|log| std::mem::take(&mut *log.borrow_mut()));
    let (synth_entry, fx_entry) = load_test_entries();
    let load = |entry: &PluginEntry, path: &str, id: &str| {
        LoadedClapPlugin::load_from_entry(
            entry,
            path,
            id,
            "",
            ClapPluginRole::Instrument,
            48_000,
            256,
            None,
        )
        .unwrap()
    };

    // A plug-in without the GUI extension reports no editor.
    let (mut fx, _fx_node) = load(&fx_entry, "/virtual/fx.clap", "org.overdaw.test.halfgain");
    assert!(!fx.has_editor());
    assert!(matches!(
        fx.open_editor("FX"),
        Err(ClapHostError::Editor(_))
    ));

    let (mut synth, _node) = load(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
    );
    assert!(synth.has_editor());
    synth.open_editor("Test Synth — Lead (Instrument)").unwrap();
    assert!(synth.editor_open());
    assert_eq!(
        take_log(),
        [
            "create floating=true",
            "title Test Synth — Lead (Instrument)",
            "show"
        ]
    );
    // Opening again just re-shows it.
    synth.open_editor("ignored").unwrap();
    assert_eq!(take_log(), ["show"]);

    // The user closes the floating window: the host destroys the editor.
    match &synth.instance {
        MainInstance::Local(instance) => instance.access_shared_handler(|h| h.closed(false)),
        _ => unreachable!(),
    }
    synth.poll_editor();
    assert!(!synth.editor_open());
    assert_eq!(take_log(), ["destroy"]);

    // Closing from OverDAW hides then destroys; dropping the plug-in cleans up too.
    synth.open_editor("again").unwrap();
    take_log();
    synth.close_editor();
    assert_eq!(take_log(), ["hide", "destroy"]);
    synth.open_editor("again").unwrap();
    take_log();
    drop(synth);
    assert_eq!(take_log(), ["hide", "destroy"]);
}

#[test]
fn clap_synth_and_effect_rack_render_and_state_roundtrip_allocation_free() {
    let synth_entry =
        unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
    let fx_entry =
        unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();

    let invalid_state = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        Some(&[0]),
    );
    assert!(matches!(invalid_state, Err(ClapHostError::State(_))));

    let state_bytes = 0.25_f32.to_le_bytes();
    let (mut loaded_synth, synth_node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        Some(&state_bytes),
    )
    .unwrap();

    assert_eq!(loaded_synth.save_state().unwrap(), state_bytes.to_vec());

    let (mut loaded_fx, fx_node) = LoadedClapPlugin::load_from_entry(
        &fx_entry,
        "/virtual/fx.clap",
        "org.overdaw.test.halfgain",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();

    let mut rack = ClapPluginRack::new(256);
    assert!(
        rack.swap_node(1, ClapPluginRole::Instrument, Some(synth_node))
            .unwrap()
            .is_none()
    );
    assert!(
        rack.swap_node(1, ClapPluginRole::Effect(0), Some(fx_node))
            .unwrap()
            .is_none()
    );

    let mut out_l = [0.0_f32; 128];
    let mut out_r = [0.0_f32; 128];

    assert_no_alloc(|| {
        rack.queue_note_on(1, 0, 69, 127, None, Some(7));
        assert!(rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
        rack.process_effect_in_place(1, &mut out_l, &mut out_r, 128, None);
    });

    let peak = out_l
        .iter()
        .chain(out_r.iter())
        .fold(0.0_f32, |m, &s| m.max(s.abs()));
    // Saved synth gain 0.25 * HalfGain effect 0.5 = 0.125
    assert!((peak - 0.125).abs() < 1e-4, "unexpected CLAP peak {peak}");

    out_l.fill(0.0);
    out_r.fill(0.0);
    assert_no_alloc(|| {
        rack.set_bypassed(1, ClapPluginRole::Instrument, true);
        assert!(!rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
        rack.set_bypassed(1, ClapPluginRole::Instrument, false);
        assert!(rack.process_instrument_add(1, &mut out_l, &mut out_r, 128, None));
    });
    assert!(out_l.iter().chain(&out_r).all(|&sample| sample == 0.0));

    let (old_inst, old_fx) = rack.take_track(1);
    loaded_synth.deactivate_node(old_inst.unwrap());
    loaded_fx.deactivate_node(old_fx.into_iter().flatten().next().unwrap());
    let old_id = loaded_synth.instance_id();
    let restarted = loaded_synth.reactivate(48_000, 128).unwrap();
    assert_ne!(loaded_synth.instance_id(), old_id);
    assert_eq!(loaded_synth.save_state().unwrap(), state_bytes);
    loaded_synth.deactivate_node(restarted);
}

#[test]
fn effect_chain_processes_every_slot_in_order_and_skips_bypassed_ones() {
    let synth_entry =
        unsafe { PluginEntry::load_from_raw(&SYNTH_ENTRY, c"/virtual/synth.clap") }.unwrap();
    let fx_entry =
        unsafe { PluginEntry::load_from_raw(&EFFECT_ENTRY, c"/virtual/fx.clap") }.unwrap();
    let state = 0.5_f32.to_le_bytes();
    let (mut synth, synth_node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        Some(&state),
    )
    .unwrap();
    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(1, ClapPluginRole::Instrument, Some(synth_node))
        .unwrap();
    let mut effects = Vec::new();
    for slot in [0_u8, 2] {
        let (loaded, node) = LoadedClapPlugin::load_from_entry(
            &fx_entry,
            "/virtual/fx.clap",
            "org.overdaw.test.halfgain",
            "",
            ClapPluginRole::Effect(slot),
            48_000,
            256,
            None,
        )
        .unwrap();
        rack.swap_node(1, ClapPluginRole::Effect(slot), Some(node))
            .unwrap();
        effects.push(loaded);
    }
    assert!(
        rack.swap_node(1, ClapPluginRole::Effect(MAX_TRACK_EFFECTS as u8), None)
            .unwrap()
            .is_none()
    );

    let peak = |rack: &mut ClapPluginRack| {
        let (mut l, mut r) = ([0.0_f32; 128], [0.0_f32; 128]);
        assert_no_alloc(|| {
            rack.queue_note_on(1, 0, 69, 127, None, Some(1));
            rack.process_instrument_add(1, &mut l, &mut r, 128, None);
            rack.process_effect_in_place(1, &mut l, &mut r, 128, None);
        });
        l.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
    };
    assert!(
        (peak(&mut rack) - 0.125).abs() < 1e-4,
        "two half-gain inserts in series"
    );
    rack.set_bypassed(1, ClapPluginRole::Effect(2), true);
    assert!(
        (peak(&mut rack) - 0.25).abs() < 1e-4,
        "a bypassed slot passes audio through"
    );

    let (inst, fx) = rack.take_track(1);
    synth.deactivate_node(inst.unwrap());
    for (loaded, node) in effects.iter_mut().zip(fx.into_iter().flatten()) {
        loaded.deactivate_node(node);
    }
}

#[test]
fn builtin_plugins_are_listed_and_render_through_the_host() {
    let builtins = builtin_clap_plugins();
    let find = |id: &str| {
        builtins
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("{id} missing"))
    };
    for id in ["org.overdaw.drums", "org.overdaw.fm-keys"] {
        assert!(
            find(id).is_instrument && !find(id).is_effect,
            "{id} should be an instrument"
        );
    }
    for id in [
        "org.overdaw.chorus",
        "org.overdaw.compressor",
        "org.overdaw.eq",
        "org.overdaw.limiter",
    ] {
        assert!(
            find(id).is_effect && !find(id).is_instrument,
            "{id} should be an effect"
        );
    }
    assert!(builtins.iter().all(|p| is_builtin_bundle(&p.path)));

    let load = |id: &str, role, state: Option<&[u8]>| {
        LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            id,
            "",
            role,
            48_000,
            256,
            state,
        )
        .unwrap()
    };
    let (mut drums, drums_node) = load("org.overdaw.drums", ClapPluginRole::Instrument, None);
    let (mut comp, comp_node) = load("org.overdaw.compressor", ClapPluginRole::Effect(0), None);
    let (_limiter, limiter_node) = load("org.overdaw.limiter", ClapPluginRole::Effect(0), None);
    assert_eq!(
        limiter_node.latency(),
        240,
        "the limiter reports its 5 ms lookahead at 48 kHz through PluginLatency"
    );

    let params = drums.list_params();
    let level = params
        .iter()
        .find(|p| p.name == "Level")
        .expect("drum level param");
    assert_eq!(level.display, "+0.0 dB");
    assert_eq!(
        drums.format_param_value(level.id, -6.0).as_deref(),
        Some("-6.0 dB")
    );

    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(1, ClapPluginRole::Instrument, Some(drums_node))
        .unwrap();
    rack.swap_node(1, ClapPluginRole::Effect(0), Some(comp_node))
        .unwrap();
    let mut out_l = [0.0_f32; 256];
    let mut out_r = [0.0_f32; 256];
    let mut peak = 0.0_f32;
    assert_no_alloc(|| {
        rack.queue_note_on(1, 10, 36, 127, None, Some(1));
        for _ in 0..8 {
            out_l.fill(0.0);
            out_r.fill(0.0);
            rack.process_instrument_add(1, &mut out_l, &mut out_r, 256, None);
            rack.process_effect_in_place(1, &mut out_l, &mut out_r, 256, None);
            peak = out_l.iter().chain(&out_r).fold(peak, |m, s| m.max(s.abs()));
        }
    });
    assert!(
        peak > 0.05 && peak <= 1.0,
        "kick through compressor peaked at {peak}"
    );

    // Saved state survives a reload with the same values.
    let (inst, fx) = rack.take_track(1);
    let state = drums.save_state().unwrap();
    drums.deactivate_node(inst.unwrap());
    comp.deactivate_node(fx.into_iter().flatten().next().unwrap());
    let (mut reloaded, node) = load(
        "org.overdaw.drums",
        ClapPluginRole::Instrument,
        Some(&state),
    );
    assert_eq!(reloaded.save_state().unwrap(), state);
    reloaded.deactivate_node(node);

    let missing = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.nope",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    );
    assert!(missing.is_err());
}

#[test]
fn sampler_full_state_loads_sample_and_honours_start() {
    // Regression test (audit P0-1 / test #1): a full ODP1+ODX1 blob
    // live-loaded into an already-mounted sampler must request a
    // restart, and after reactivation the loaded PCM must sound from
    // the Start parameter (0.5), not from frame 0.
    let frames = 48_000usize;
    let left: Vec<f32> = (0..frames)
        .map(|i| if i < frames / 2 { 0.0 } else { 0.8 })
        .collect();
    let right = left.clone();
    let existing = daw_plugins::preset_state("org.overdaw.sampler", &[(2, 0.5), (3, 1.0)])
        .expect("sampler preset state");
    let blob = pack_full_state(&existing, 48_000, &left, &right);

    let (mut loaded, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.sampler",
        "",
        ClapPluginRole::Instrument,
        48_000,
        512,
        None,
    )
    .unwrap();
    let mut rack = ClapPluginRack::new(512);
    rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
        .unwrap();

    loaded.load_state(&blob).unwrap();
    loaded.poll_main_thread();
    assert!(
        loaded.take_restart_requested(),
        "an extra-state change must request reactivation"
    );
    let (retired, _) = rack.take_track(1);
    loaded.deactivate_node(retired.expect("mounted sampler node"));
    let node = loaded.reactivate(48_000, 512).unwrap();
    rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
        .unwrap();

    rack.queue_note_on(1, 0, 60, 127, None, Some(1));
    let mut out_l = [0.0_f32; 512];
    let mut out_r = [0.0_f32; 512];
    rack.process_instrument_add(1, &mut out_l, &mut out_r, 512, None);
    // Start=0.5 lands in the loud half immediately: after the 5 ms
    // attack the settled constant PCM sits near +0.8 (the fallback
    // bass would oscillate through zero instead).
    assert!(
        out_l[256..].iter().all(|s| *s > 0.2),
        "loaded sample should sound from Start=0.5 in the first block"
    );
    assert!(out_r[256..].iter().all(|s| *s > 0.2));

    let (retired, _) = rack.take_track(1);
    if let Some(node) = retired {
        loaded.deactivate_node(node);
    }
}

#[test]
fn state_snapshots_only_happen_after_a_change() {
    let (mut comp, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.compressor",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(1, ClapPluginRole::Effect(0), Some(node))
        .unwrap();
    let mut l = [0.0_f32; 256];
    let mut r = [0.0_f32; 256];
    rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
    // Idle: nothing to snapshot, repeatedly.
    assert!(comp.save_state_if_dirty().is_none());
    assert!(comp.save_state_if_dirty().is_none());

    // A host parameter change applied by the audio thread dirties the state once.
    let before = comp.save_state().unwrap();
    let param = comp.list_params()[0].clone();
    rack.queue_param_value(1, ClapPluginRole::Effect(0), param.id, param.min_value);
    rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
    let after = comp
        .save_state_if_dirty()
        .expect("applied param change marks the state dirty")
        .unwrap();
    assert_ne!(before, after);
    assert!(
        comp.save_state_if_dirty().is_none(),
        "flag clears on snapshot"
    );

    // The flag is sticky across polls until a snapshot consumes it.
    rack.queue_param_value(1, ClapPluginRole::Effect(0), param.id, param.max_value);
    rack.process_effect_in_place(1, &mut l, &mut r, 256, None);
    assert!(comp.poll_dirty());
    assert!(comp.poll_dirty());
    assert!(comp.save_state_if_dirty().is_some());

    let (_, fx) = rack.take_track(1);
    comp.deactivate_node(fx.into_iter().flatten().next().unwrap());
}

#[test]
fn drum_pad_mix_edits_apply_live_without_restart() {
    let rate = 48_000;
    let pcm: Vec<f32> = (0..24_000)
        .map(|i| ((i as f32) * 0.05).sin() * 0.5)
        .collect();
    let meta = DrumPadMeta {
        one_shot: true,
        ..Default::default()
    };
    let state = update_pad_in_state(&[], 0, &meta, Some((rate, &pcm, &pcm)));
    let (mut rack_plugin, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        daw_plugins::DRUM_RACK_ID,
        "",
        ClapPluginRole::Instrument,
        rate,
        256,
        Some(&state),
    )
    .unwrap();
    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(1, ClapPluginRole::Instrument, Some(node))
        .unwrap();
    let mut l = [0.0_f32; 256];
    let mut r = [0.0_f32; 256];
    let mut block_peak = |rack: &mut ClapPluginRack| {
        l.fill(0.0);
        r.fill(0.0);
        rack.process_instrument_add(1, &mut l, &mut r, 256, None);
        l.iter().fold(0.0_f32, |m, s| m.max(s.abs()))
    };
    rack.queue_note_on(1, 0, daw_plugins::RACK_BASE_KEY, 127, None, Some(1));
    let loud = block_peak(&mut rack);
    assert!(loud > 0.05, "pad sounds ({loud})");

    // A gain-only edit reloads state without restarting the plug-in.
    let quieter = DrumPadMeta {
        gain_db: -12.0,
        ..parse_pad_metas(&state)[0].clone()
    };
    let edited = update_pad_in_state(&state, 0, &quieter, None);
    assert!(
        !rack_plugin.take_restart_requested(),
        "no restart pending after load"
    );
    rack_plugin.load_state(&edited).unwrap();
    assert!(
        !rack_plugin.take_restart_requested(),
        "no restart for a mix edit"
    );
    let after = block_peak(&mut rack);
    assert!(after > 0.0, "the sounding voice survives the edit");
    assert!(
        after < loud * 0.5,
        "new gain applies live ({after} vs {loud})"
    );

    // Replacing PCM still needs re-activation.
    let other: Vec<f32> = pcm.iter().map(|s| -s).collect();
    let replaced = update_pad_in_state(&edited, 0, &quieter, Some((rate, &other, &other)));
    rack_plugin.load_state(&replaced).unwrap();
    assert!(rack_plugin.take_restart_requested());

    let (inst, _) = rack.take_track(1);
    rack_plugin.deactivate_node(inst.unwrap());
}

#[test]
fn loop_repeats_and_chord_voices_get_distinct_clap_note_ids() {
    let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.drums",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    assert!(node.supports_clap_notes);
    let base = 7_u64;
    // IDs that the old `id & 0x3FFF_FFFF` truncation collapsed onto `base`.
    let ids = [
        base,
        base | (1 << 44) | (1 << 63),
        base ^ (1 << 60),
        daw_core::derive_note_id(base, daw_core::NoteSalt::LoopIteration(1)),
        daw_core::derive_note_id(base, daw_core::NoteSalt::ChordInterval(1)),
    ];
    for id in ids {
        node.queue_note_on(0, 36, 100, None, Some(id));
    }
    let clap_ids = |node: &ClapAudioNode, want_on: bool| -> Vec<i32> {
        node.input_events
            .iter()
            .filter_map(|e| {
                if want_on {
                    e.as_event::<NoteOnEvent>().map(|n| n.as_raw().note_id)
                } else {
                    e.as_event::<NoteOffEvent>().map(|n| n.as_raw().note_id)
                }
            })
            .collect()
    };
    let on = clap_ids(&node, true);
    assert_eq!(on.len(), ids.len());
    let unique: HashSet<i32> = on.iter().copied().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "every voice has its own CLAP ID: {on:?}"
    );
    assert!(on.iter().all(|&id| id >= 0));

    node.input_events.clear();
    // Release in reverse: each off targets exactly its own on.
    for id in ids.iter().rev() {
        node.queue_note_off(0, 36, None, Some(*id));
    }
    let mut off = clap_ids(&node, false);
    off.reverse();
    assert_eq!(off, on);
    // An off for a note that never started sends nothing.
    node.input_events.clear();
    node.queue_note_off(0, 36, None, Some(999));
    assert!(clap_ids(&node, false).is_empty());
    drums.deactivate_node(node);
}

#[test]
fn saturated_event_buffer_keeps_notes_and_reports_dropped_params() {
    let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.drums",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    let param = drums.list_params()[0].id;
    let mut queued = 0;
    let mut dropped = 0;
    for i in 0..2_000 {
        if node.queue_automation_value(param, f64::from(i % 7) * 0.1) {
            queued += 1;
        } else {
            dropped += 1;
        }
    }
    assert!(queued > 0 && dropped > 0, "params saturate their share");
    let count = |node: &ClapAudioNode, on: bool| {
        node.input_events
            .iter()
            .filter(|e| {
                if on {
                    e.as_event::<NoteOnEvent>().is_some()
                } else {
                    e.as_event::<NoteOffEvent>().is_some()
                }
            })
            .count()
    };
    // A chord still gets through a block saturated by automation...
    for (i, pitch) in [36_u8, 40, 43, 47].iter().enumerate() {
        node.queue_note_on(0, *pitch, 100, None, Some(i as u64 + 1));
    }
    assert_eq!(count(&node, true), 4);
    // ...and so do all of its releases, without wiping queued events.
    for (i, pitch) in [36_u8, 40, 43, 47].iter().enumerate() {
        node.queue_note_off(10, *pitch, None, Some(i as u64 + 1));
    }
    assert_eq!(count(&node, true), 4, "note-ons survive");
    assert_eq!(count(&node, false), 4);
    assert!(node.input_events.len() as usize > queued, "params kept");
    drums.deactivate_node(node);
}

#[test]
fn plugins_saved_on_another_machine_relink_by_plugin_id() {
    let dir = std::env::temp_dir().join(format!("overdaw_relink_{}", std::process::id()));
    let local_bundle = dir.join("Fancy.clap");
    let mut project = daw_core::Project::demo_4bar();
    let track = project.tracks[0].id;
    let foreign = daw_core::ClapPluginConfig {
        bundle_path: "/Library/Audio/Plug-Ins/CLAP/Fancy.clap".to_owned(),
        plugin_id: "com.example.fancy".to_owned(),
        state_blob: vec![1, 2, 3].into(),
        ..Default::default()
    };
    let unknown = daw_core::ClapPluginConfig {
        bundle_path: "C:/Elsewhere/Gone.clap".to_owned(),
        plugin_id: "com.example.gone".to_owned(),
        ..Default::default()
    };
    let builtin = daw_core::ClapPluginConfig {
        bundle_path: BUILTIN_BUNDLE_PATH.to_owned(),
        plugin_id: "org.overdaw.eq".to_owned(),
        ..Default::default()
    };
    project.track_mut(track).unwrap().clap_effects =
        vec![foreign, unknown.clone(), builtin.clone()];
    project.master_effects = vec![daw_core::ClapPluginConfig {
        bundle_path: "/usr/lib/clap/Fancy.clap".to_owned(),
        plugin_id: "com.example.fancy".to_owned(),
        ..Default::default()
    }];
    let discovered = vec![DiscoveredClapPlugin {
        path: local_bundle.clone(),
        id: "com.example.fancy".to_owned(),
        name: "Fancy".to_owned(),
        vendor: None,
        version: None,
        description: None,
        features: Vec::new(),
        is_instrument: false,
        is_effect: true,
        has_sidechain: false,
    }];
    assert_eq!(relink_missing_plugins(&mut project, &discovered), 2);
    let effects = &project.track(track).unwrap().clap_effects;
    assert_eq!(effects[0].bundle_path, local_bundle.display().to_string());
    assert_eq!(&*effects[0].state_blob, &[1, 2, 3], "state untouched");
    assert_eq!(effects[1], unknown, "no local match keeps the saved path");
    assert_eq!(effects[2], builtin);
    assert_eq!(
        project.master_effects[0].bundle_path,
        local_bundle.display().to_string()
    );
    assert_eq!(relink_missing_plugins(&mut project, &[]), 0);
}

#[test]
fn instrument_events_use_the_track_midi_channel() {
    let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.drums",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.set_midi_channel(5);
    node.queue_note_on(0, 36, 100, None, Some(1));
    node.queue_note_off(10, 36, None, Some(1));
    let channels: Vec<i16> = node
        .input_events
        .iter()
        .filter_map(|e| {
            e.as_event::<NoteOnEvent>()
                .map(|n| n.as_raw().channel)
                .or_else(|| e.as_event::<NoteOffEvent>().map(|n| n.as_raw().channel))
        })
        .collect();
    assert_eq!(channels, vec![5, 5]);
    node.set_midi_channel(200);
    node.input_events.clear();
    node.queue_note_on(0, 36, 100, None, None);
    let channel = node
        .input_events
        .iter()
        .find_map(|e| e.as_event::<NoteOnEvent>().map(|n| n.as_raw().channel));
    assert_eq!(channel, Some(15), "clamped to 0..=15");
    drums.deactivate_node(node);
}

#[test]
fn pressure_uses_midi_aftertouch_or_clap_pressure_expressions() {
    let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.drums",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.set_midi_channel(5);

    // MIDI dialect: 2-byte channel pressure and 3-byte poly pressure.
    node.supports_midi_notes = true;
    node.supports_clap_notes = false;
    node.input_events.clear();
    node.queue_channel_pressure(3, 99, None);
    node.queue_poly_pressure(4, 60, 77, Some(2));
    let midi: Vec<[u8; 3]> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<MidiEvent>().map(|m| m.data()))
        .collect();
    assert_eq!(midi, vec![[0xD5, 99, 0], [0xA2, 60, 77]]);

    // CLAP-note-only plug-ins get pressure note expressions instead.
    node.supports_midi_notes = false;
    node.supports_clap_notes = true;
    node.input_events.clear();
    node.queue_channel_pressure(0, 127, None);
    node.queue_poly_pressure(0, 64, 0, Some(1));
    let expressions: Vec<(i16, i16, i32, f64)> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<NoteExpressionEvent>())
        .map(|e| {
            assert_eq!(e.expression_type(), Some(NoteExpressionType::Pressure));
            let raw = e.as_raw();
            (raw.channel, raw.key, raw.note_id, e.value())
        })
        .collect();
    assert_eq!(
        expressions,
        vec![(5, -1, -1, 1.0), (1, 64, -1, 0.0)],
        "channel pressure addresses every key; poly pressure one key"
    );

    node.input_events.clear();
    node.queue_bend_with_range(0, 2048, Some(3), 48);
    node.queue_control_change(0, 74, 127, Some(4));
    let expression: Vec<_> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<NoteExpressionEvent>())
        .map(|e| (e.as_raw().channel, e.expression_type(), e.value()))
        .collect();
    assert_eq!(
        expression,
        [
            (3, Some(NoteExpressionType::Tuning), 12.),
            (4, Some(NoteExpressionType::Brightness), 1.)
        ]
    );
    node.input_events.clear();
    for ch in [2, 3] {
        node.queue_note_on(0, 60, 100, Some(ch), None);
    }
    let ids: Vec<_> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<NoteOnEvent>())
        .map(|n| n.as_raw().note_id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);

    // Bypassed nodes drop pressure like every other note event.
    node.set_bypassed(true);
    node.input_events.clear();
    node.queue_channel_pressure(0, 10, None);
    assert_eq!(node.input_events.len(), 0);
    node.set_bypassed(false);
    drums.deactivate_node(node);
}

#[test]
fn changing_the_midi_channel_releases_held_notes() {
    let (mut drums, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.drums",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.set_midi_channel(5);
    node.queue_note_on(0, 36, 100, None, Some(1));
    assert!(node.held_seq_notes.iter().any(Option::is_some));
    node.input_events.clear();
    node.set_midi_channel(6);
    assert!(
        node.held_seq_notes.iter().all(Option::is_none),
        "held voices are released when the channel changes"
    );
    assert!(
        !node.input_events.is_empty(),
        "a choke / all-notes-off is queued on the old channel"
    );
    drums.deactivate_node(node);
}

#[test]
fn master_effect_sidechain_marks_its_source_as_tapped() {
    let mut rack = ClapPluginRack::new(256);
    rack.set_sidechain_source(daw_core::MASTER_BUS_ID, 0, 42);
    assert!(
        rack.is_sidechain_source(42),
        "the dedicated master slot must participate in sidechain source detection"
    );
    assert!(!rack.is_sidechain_source(41));
    assert!(rack.is_master_sidechain_source(42));
    assert!(!rack.is_master_sidechain_source(41));
}

#[test]
fn refused_note_off_is_not_emitted_on_midi_dialect_plugins() {
    // Regression test: when the 129th sequenced note-on is refused
    // (held-note table full), its note-off must not emit a MIDI
    // note-off either — that would cut an earlier held voice on the
    // same pitch. The CLAP branch already skipped it via `clap_id`.
    let (synth_entry, _) = load_test_entries();
    let (_loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "Synth",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.supports_clap_notes = false;
    node.supports_midi_notes = true;
    for id in 0..MAX_HELD_SEQ_NOTES as u64 {
        node.queue_note_on(0, 60, 100, None, Some(id));
    }
    assert!(node.held_seq_notes.iter().all(Option::is_some));
    node.input_events.clear();
    let refused = MAX_HELD_SEQ_NOTES as u64;
    node.queue_note_on(0, 60, 100, None, Some(refused));
    assert!(
        node.input_events.is_empty(),
        "refused note-on emits nothing"
    );
    node.queue_note_off(0, 60, None, Some(refused));
    assert!(
        node.input_events.is_empty(),
        "refused note-off must not cut a held voice on a MIDI-dialect plug-in"
    );
    // A matched note-off still emits its MIDI note-off.
    node.queue_note_off(0, 60, None, Some(0));
    assert_eq!(node.input_events.len(), 1, "matched note-off is emitted");
}

#[test]
fn held_note_table_overflow_refuses_the_note_on_instead_of_leaking() {
    let (synth_entry, _) = load_test_entries();
    let (_loaded, mut node) = LoadedClapPlugin::load_from_entry(
        &synth_entry,
        "/virtual/synth.clap",
        "org.overdaw.test.synth",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.input_events.clear();
    for id in 0..MAX_HELD_SEQ_NOTES as u64 {
        node.queue_note_on(0, 60, 100, None, Some(id));
    }
    assert!(node.held_seq_notes.iter().all(Option::is_some));
    let queued = node.input_events.len();
    node.queue_note_on(0, 60, 100, None, Some(MAX_HELD_SEQ_NOTES as u64));
    assert_eq!(
        node.input_events.len(),
        queued,
        "an unmatched note-on must not be emitted when the table is full"
    );
    node.queue_note_off(0, 60, None, Some(MAX_HELD_SEQ_NOTES as u64));
    assert!(
        node.held_seq_notes.iter().all(Option::is_some),
        "the refused note-off must not steal a held voice"
    );
}

#[test]
fn isolated_compressor_distinguishes_disconnected_and_connected_silence() {
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let load = || {
        LoadedClapPlugin::load_from_path(
            path,
            "org.overdaw.compressor",
            "",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap()
    };
    let (mut native, mut direct) = load();
    let (mut remote, mut isolated) = load();
    isolated.isolate(path, 48_000, None).unwrap();
    assert_eq!(direct.latency(), 0);
    assert_eq!(isolated.latency(), 512);
    let silence = [0.; 128];
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    for block in 0..36 {
        // Assemble each 256-frame quantum from two callbacks. Route a
        // silent detector, disconnect it, then deliberately reconnect.
        let sc = (!(8..24).contains(&block)).then_some((&silence[..], &silence[..]));
        for (node, output) in [(&mut direct, &mut expected), (&mut isolated, &mut actual)] {
            let (mut left, mut right) = ([0.; 128], [0.; 128]);
            assert_no_alloc(|| {
                node.process_block_sc(
                    &[0.9; 128],
                    &[-0.7; 128],
                    sc,
                    &mut left,
                    &mut right,
                    128,
                    None,
                )
            });
            output.extend_from_slice(&left);
            output.extend_from_slice(&right);
        }
        if block % 2 == 1 {
            wait_for_iso_quanta(&isolated, block / 2 + 1);
        }
    }
    assert!(actual[..2 * 512].iter().all(|&s| s == 0.));
    assert!(
        (expected[7 * 256] - 0.9).abs() < 1e-5,
        "silent key must not self-compress"
    );
    assert!(
        expected[23 * 256] < expected[7 * 256] * 0.6,
        "self-compression must be audible"
    );
    let diff = expected
        .iter()
        .zip(&actual[2 * 512..])
        .map(|(a, b)| (a - b).abs())
        .fold(0_f32, f32::max);
    assert!(diff < 1e-5, "isolated detector diverged by {diff}");
    native.deactivate_node(direct);
    remote.deactivate_node(isolated);
}

#[test]
fn isolated_state_deadline_allows_retry_and_never_returns_a_stale_edit() {
    use std::time::{Duration, Instant};
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        path,
        "org.overdaw.compressor",
        "",
        ClapPluginRole::Effect(0),
        48_000,
        256,
        None,
    )
    .unwrap();
    node.isolate(path, 48_000, None).unwrap();
    let original = loaded.save_state().unwrap();
    let expire = |node: &ClapAudioNode| {
        let backend = node.isolated.as_ref().unwrap();
        // A zero-duration receive can succeed if the child has already
        // replied. Hold the FIFO before SAVE until the caller times out.
        let hold = backend.control_fence();
        assert!(backend.save_state(Duration::ZERO).is_none());
        assert!(
            !backend.crashed(),
            "missing a state deadline is not a crash"
        );
        drop(hold);
        // The late reply must be queued before the next edit, otherwise
        // the child could snapshot the new value and mask a stale read.
        backend
            .control_fence()
            .recv_timeout(Duration::from_secs(3))
            .expect("child did not finish the timed-out save");
    };
    let retry = |loaded: &mut LoadedClapPlugin| {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(blob) = loaded.save_state() {
                break blob;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    expire(&node);
    assert_eq!(retry(&mut loaded), original);
    expire(&node);
    node.queue_param_value(0, -36.);
    assert!(loaded.save_state().is_err());
    node.process_block(
        &[0.2; 256],
        &[-0.2; 256],
        &mut [0.; 256],
        &mut [0.; 256],
        256,
        None,
    );
    wait_for_iso_quanta(&node, 1);
    assert_ne!(
        retry(&mut loaded),
        original,
        "a timed-out snapshot predating an edit must be discarded"
    );
    assert!(!node.processing_failed());
    loaded.deactivate_node(node);
}

#[test]
fn isolated_event_saturation_keeps_pedal_up_and_bend_center() {
    use crate::plugin_isolation::{EVENT_CC, EVENT_NOTE_OFF, EVENT_PITCH_BEND, MAX_EVENTS};
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        path,
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.isolate(path, 48_000, None).unwrap();
    assert!(node.supports_midi_notes);
    assert_no_alloc(|| {
        node.queue_note_on(0, 60, 100, Some(4), Some(3));
        node.queue_control_change(0, 64, 127, Some(4));
        node.queue_pitch_bend(0, 512, Some(4));
        for _ in 0..MAX_EVENTS {
            node.queue_channel_pressure(2, 80, Some(4));
        }
        node.queue_note_off(3, 60, Some(4), Some(3));
        node.queue_control_change(4, 64, 0, Some(4));
        node.queue_pitch_bend(5, 0, Some(4));
    });
    assert!(node.dropped_mirror_events() > 0);
    let events = node.iso_events.as_slice();
    assert!(
        events
            .iter()
            .any(|e| e.kind == EVENT_NOTE_OFF && e.note_id == Some(3))
    );
    assert!(
        events
            .iter()
            .any(|e| e.kind == EVENT_CC && e.a == 64 && e.b == 0 && e.channel == Some(4))
    );
    assert!(
        events
            .iter()
            .any(|e| e.kind == EVENT_PITCH_BEND && e.a == 0 && e.channel == Some(4))
    );
    loaded.deactivate_node(node);
}

#[test]
fn sequencer_stop_clears_member_controllers_even_after_note_off() {
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    assert!(node.supports_midi_notes);
    node.queue_note_on(0, 60, 100, Some(7), Some(1));
    node.queue_control_change(1, 64, 127, Some(7));
    node.queue_bend_with_range(2, 2048, Some(7), 48);
    node.queue_note_off(3, 60, Some(7), Some(1));
    node.queue_note_on(4, 62, 100, Some(8), None);
    node.process_block(&[], &[], &mut [0.; 256], &mut [0.; 256], 256, None);
    assert_no_alloc(|| node.release_sequencer_notes());
    let events: Vec<_> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<MidiEvent>().map(|m| m.data()))
        .collect();
    assert!(events.contains(&[0xB7, 64, 0]), "{events:?}");
    assert!(events.contains(&[0xE7, 0, 64]), "{events:?}");
    assert!(
        !events.iter().any(|e| e[0] & 15 == 8),
        "don't touch a live-only member channel"
    );
    loaded.deactivate_node(node);
}

#[test]
fn controller_only_lanes_reset_on_stop_but_live_only_lanes_do_not() {
    use crate::synth::NoteSource;
    let (mut loaded, node) = LoadedClapPlugin::load_from_path(
        Path::new(BUILTIN_BUNDLE_PATH),
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    let mut rack = ClapPluginRack::new(256);
    rack.swap_node(42, ClapPluginRole::Instrument, Some(node))
        .unwrap();
    assert_no_alloc(|| {
        rack.queue_control_change_from(42, Some(9), 64, 127, NoteSource::Sequencer);
        rack.queue_bend_with_range(42, Some(10), 2048, 48, NoteSource::Sequencer);
        rack.queue_control_change_from(42, Some(11), 64, 127, NoteSource::Live);
        rack.queue_bend_with_range(42, Some(12), 2048, 48, NoteSource::Live);
        rack.release_sequencer_notes();
    });
    let mut node = rack
        .swap_node(42, ClapPluginRole::Instrument, None)
        .unwrap()
        .unwrap();
    let events: Vec<_> = node
        .input_events
        .iter()
        .filter_map(|e| e.as_event::<MidiEvent>().map(|m| m.data()))
        .collect();
    assert!(
        events.contains(&[0xB9, 64, 0]) && events.contains(&[0xEA, 0, 64]),
        "{events:?}"
    );
    assert!(
        !events.contains(&[0xBB, 64, 0]) && !events.contains(&[0xEC, 0, 64]),
        "{events:?}"
    );
    node.input_events.clear();
    node.release_sequencer_notes();
    assert_eq!(
        node.input_events.len(),
        2,
        "only default-channel resets remain"
    );
    loaded.deactivate_node(node);
}

/// Pressure traffic in a single callback or earlier slices of the same
/// quantum must not make a knob edit look permanently in flight.
fn check_saturated_edit(split: bool, releases_only: bool) {
    use crate::plugin_isolation::MAX_EVENTS;
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        path,
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.isolate(path, 48_000, None).unwrap();
    let param = loaded.list_params()[0].clone();
    let target = if param.value == param.min_value {
        param.max_value
    } else {
        param.min_value
    };
    let process = |node: &mut ClapAudioNode, frames: usize| {
        node.process_block(
            &[0.; 256],
            &[0.; 256],
            &mut [0.; 256],
            &mut [0.; 256],
            frames,
            None,
        );
    };
    let (automation, modulation) = assert_no_alloc(|| {
        for _ in 0..MAX_EVENTS {
            if releases_only {
                node.queue_control_change(0, 64, 0, Some(4));
            } else {
                node.queue_channel_pressure(0, 80, Some(4));
            }
        }
        if split {
            process(&mut node, 128);
        }
        let automation = node.queue_automation_value(param.id, target);
        let modulation = node.queue_param_mod(param.id, 0.1);
        node.queue_param_value(param.id, target);
        if !releases_only {
            // The next pedal-up after the 16 release slots fill must
            // displace pressure rather than the manual edit.
            for _ in 0..17 {
                node.queue_control_change(1, 64, 0, Some(4));
            }
        }
        process(&mut node, if split { 128 } else { 256 });
        (automation, modulation)
    });
    wait_for_iso_quanta(&node, 1);
    for block in 2..=4 {
        process(&mut node, 256);
        wait_for_iso_quanta(&node, block);
    }
    assert!(!node.processing_failed());
    assert!(node.dropped_mirror_events() > 0);
    let snapshot = loaded.save_state_clearing_dirty();
    let actual = loaded.list_params()[0].value;
    loaded.deactivate_node(node);
    // Never sacrifice a release just to make room for a knob change.
    let expected = if releases_only { param.value } else { target };
    assert!(
        snapshot.is_ok() && (actual - expected).abs() < 1e-5 && !automation && !modulation,
        "saved={:?}, expected={expected} actual={actual}, automation={automation}, modulation={modulation}",
        snapshot.as_ref().map(|v| v.len())
    );
}

#[test]
fn isolated_manual_edit_survives_full_mirror() {
    check_saturated_edit(false, false);
}

#[test]
fn isolated_manual_edit_survives_full_quantum_across_callbacks() {
    check_saturated_edit(true, false);
}

#[test]
fn isolated_manual_edit_rejected_by_all_releases_never_blocks_save() {
    check_saturated_edit(false, true);
}

#[test]
fn isolated_manual_edit_rejected_by_previous_slice_never_blocks_save() {
    check_saturated_edit(true, true);
}

/// A hand edit lost after it was accepted (reset, missed quantum, bypass)
/// is sent again, so saving does not stay blocked until the next knob move.
#[test]
fn isolated_manual_edit_lost_on_the_way_is_resent_and_unblocks_save() {
    let path = Path::new(BUILTIN_BUNDLE_PATH);
    let (mut loaded, mut node) = LoadedClapPlugin::load_from_path(
        path,
        "org.overdaw.fm-keys",
        "",
        ClapPluginRole::Instrument,
        48_000,
        256,
        None,
    )
    .unwrap();
    node.isolate(path, 48_000, None).unwrap();
    let param = loaded.list_params()[0].clone();
    let target = if param.value == param.min_value {
        param.max_value
    } else {
        param.min_value
    };
    node.queue_param_value(param.id, target);
    // What a reset or a rejected quantum does to the queued edit.
    node.iso_events.clear();
    let mut processed = 0;
    for _ in 0..(ISO_EDIT_RESEND_BLOCKS as usize + 8) {
        assert_no_alloc(|| {
            node.process_block(
                &[0.; 256],
                &[0.; 256],
                &mut [0.; 256],
                &mut [0.; 256],
                256,
                None,
            );
        });
        processed += 1;
        wait_for_iso_quanta(&node, processed);
    }
    let snapshot = loaded.save_state_clearing_dirty();
    let actual = loaded.list_params()[0].value;
    loaded.deactivate_node(node);
    assert!(snapshot.is_ok(), "save must not stay blocked: {snapshot:?}");
    assert!(
        (actual - target).abs() < 1e-5,
        "the lost value reached the plug-in"
    );
}
