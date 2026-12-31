// Test fixture: the `gain` example from the `vst3` crate 0.3.0
// (https://github.com/coupler-rs/vst3-rs, MIT OR Apache-2.0), with this
// header, the lint allowance below, edition-2024 `unsafe(no_mangle)`, and an
// OverDAW addition: on Linux the controller keeps its component handler and
// offers a test editor view (`mod view` at the end), the gain shows in
// decibels, and an auxiliary input bus ("Sidechain", off by default, as wide
// as the main bus) is added to the output, and a block that starts at
// SLOW_BLOCK or above takes SLOW_BLOCK_TIME, so a test can make a host's
// helper fall behind. Built by `cargo test` as the `vst3_test_gain` example;
// the Linux VST3 tests bundle it as a .vst3 and load it in
// overdaw-plugin-host.
#![allow(unsafe_op_in_unsafe_fn, clippy::all, clippy::unwrap_used)]
#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]

use std::cell::Cell;
use std::ffi::{CString, c_char, c_void};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::{ptr, slice};

use vst3::{Class, ComRef, ComWrapper, Steinberg::Vst::*, Steinberg::*, uid};

/// Louder than any test signal that is not asking for a slow block.
const SLOW_BLOCK: f32 = 64.0;
const SLOW_BLOCK_TIME: std::time::Duration = std::time::Duration::from_millis(20);

fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let c_string = CString::new(src).unwrap_or_else(|_| CString::default());
    let bytes = c_string.as_bytes_with_nul();

    for (src, dst) in bytes.iter().zip(dst.iter_mut()) {
        *dst = *src as c_char;
    }

    if bytes.len() > dst.len() {
        if let Some(last) = dst.last_mut() {
            *last = 0;
        }
    }
}

fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let mut len = 0;
    for (src, dst) in src.encode_utf16().zip(dst.iter_mut()) {
        *dst = src as TChar;
        len += 1;
    }

    if len < dst.len() {
        dst[len] = 0;
    } else if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

unsafe fn len_wstring(string: *const TChar) -> usize {
    let mut len = 0;

    while *string.offset(len) != 0 {
        len += 1;
    }

    len as usize
}

const PLUGIN_NAME: &'static str = "Gain (vst3-rs example plugin)";
const MONO_NAME: &'static str = "Gain Mono (vst3-rs example plugin)";

// Each fixture runs alone in its own helper. These two test presets exercise
// genuine VST3 restartComponent notifications from its controller.
static AUX_REMOVED: AtomicBool = AtomicBool::new(false);
static EXTRA_LATENCY: AtomicBool = AtomicBool::new(false);

struct GainProcessor {
    gain: AtomicU64,
    /// 2, or 1 for the mono class: a plug-in that refuses stereo buses.
    channels: i32,
    /// Like LSP's VST3s, which crash on a state given before
    /// setupProcessing, this one refuses it.
    set_up: AtomicBool,
}

impl Class for GainProcessor {
    type Interfaces = (IComponent, IAudioProcessor, IProcessContextRequirements);
}

impl GainProcessor {
    const CID: TUID = uid(0x6E332252, 0x54224A00, 0xAA69301A, 0xF318797D);
    const MONO_CID: TUID = uid(0x6E332252, 0x54224A00, 0xAA69301A, 0xF318797E);

    fn new(channels: i32) -> GainProcessor {
        GainProcessor {
            gain: AtomicU64::new(1.0f64.to_bits()),
            channels,
            set_up: AtomicBool::new(false),
        }
    }

    fn arrangement(&self) -> SpeakerArrangement {
        if self.channels == 1 {
            SpeakerArr::kMono
        } else {
            SpeakerArr::kStereo
        }
    }
}

impl IPluginBaseTrait for GainProcessor {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IComponentTrait for GainProcessor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        *class_id = GainController::CID;
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, mediaType: MediaType, dir: BusDirection) -> i32 {
        match mediaType as BusDirections {
            MediaTypes_::kAudio => match dir as BusDirections {
                BusDirections_::kInput => {
                    if AUX_REMOVED.load(Ordering::Acquire) {
                        1
                    } else {
                        2
                    }
                }
                BusDirections_::kOutput => 1,
                _ => 0,
            },
            MediaTypes_::kEvent => 0,
            _ => 0,
        }
    }

    unsafe fn getBusInfo(
        &self,
        mediaType: MediaType,
        dir: BusDirection,
        index: i32,
        bus: *mut BusInfo,
    ) -> tresult {
        match mediaType as MediaTypes {
            MediaTypes_::kAudio => match dir as BusDirections {
                BusDirections_::kInput => match index {
                    0 => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kInput as BusDirection;
                        bus.channelCount = self.channels;
                        copy_wstring("Input", &mut bus.name);
                        bus.busType = BusTypes_::kMain as BusType;
                        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;

                        kResultOk
                    }
                    1 => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kInput as BusDirection;
                        bus.channelCount = self.channels;
                        copy_wstring("Sidechain", &mut bus.name);
                        bus.busType = BusTypes_::kAux as BusType;
                        bus.flags = 0;

                        kResultOk
                    }
                    _ => kInvalidArgument,
                },
                BusDirections_::kOutput => match index {
                    0 => {
                        let bus = &mut *bus;

                        bus.mediaType = MediaTypes_::kAudio as MediaType;
                        bus.direction = BusDirections_::kOutput as BusDirection;
                        bus.channelCount = self.channels;
                        copy_wstring("Output", &mut bus.name);
                        bus.busType = BusTypes_::kMain as BusType;
                        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32 as uint32;

                        kResultOk
                    }
                    _ => kInvalidArgument,
                },
                _ => kInvalidArgument,
            },
            MediaTypes_::kEvent => kInvalidArgument,
            _ => kInvalidArgument,
        }
    }

    unsafe fn getRoutingInfo(
        &self,
        _in_info: *mut RoutingInfo,
        _out_info: *mut RoutingInfo,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        media_type: MediaType,
        dir: BusDirection,
        index: i32,
        state: TBool,
    ) -> tresult {
        // The latency preset needs its aux input. A restart should not
        // force main-only mode on a plug-in still offering a working key.
        if EXTRA_LATENCY.load(Ordering::Acquire)
            && media_type == MediaTypes_::kAudio as MediaType
            && dir == BusDirections_::kInput as BusDirection
            && index == 1
            && state == 0
        {
            return kResultFalse;
        }
        kResultOk
    }

    unsafe fn setActive(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        if !self.set_up.load(Ordering::Relaxed) {
            return kResultFalse;
        }
        match read_gain(state) {
            Some(gain) => {
                self.gain.store(gain.to_bits(), Ordering::Relaxed);
                kResultOk
            }
            None => kResultFalse,
        }
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        write_gain(state, f64::from_bits(self.gain.load(Ordering::Relaxed)))
    }
}

/// The component state: the gain as 8 little-endian bytes.
unsafe fn read_gain(stream: *mut IBStream) -> Option<f64> {
    let stream = ComRef::from_raw(stream)?;
    let mut bytes = [0u8; 8];
    let mut read = 0;
    let ok = stream.read(bytes.as_mut_ptr().cast(), 8, &mut read) == kResultOk;
    (ok && read == 8).then(|| f64::from_le_bytes(bytes))
}

unsafe fn write_gain(stream: *mut IBStream, gain: f64) -> tresult {
    let Some(stream) = ComRef::from_raw(stream) else {
        return kInvalidArgument;
    };
    let mut bytes = gain.to_le_bytes();
    let mut written = 0;
    stream.write(bytes.as_mut_ptr().cast(), 8, &mut written)
}

impl IAudioProcessorTrait for GainProcessor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: i32,
        outputs: *mut SpeakerArrangement,
        num_outs: i32,
    ) -> tresult {
        if !(1..=2).contains(&num_ins) || num_outs != 1 {
            return kResultFalse;
        }

        let inputs = slice::from_raw_parts(inputs, num_ins as usize);
        if inputs.iter().any(|&arr| arr != self.arrangement()) || *outputs != self.arrangement() {
            return kResultFalse;
        }

        kResultTrue
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: i32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        match dir as BusDirections {
            BusDirections_::kInput => {
                if index == 0 || index == 1 {
                    *arr = self.arrangement();
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            BusDirections_::kOutput => {
                if index == 0 {
                    *arr = self.arrangement();
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn canProcessSampleSize(&self, symbolic_sample_size: i32) -> tresult {
        match symbolic_sample_size as SymbolicSampleSizes {
            SymbolicSampleSizes_::kSample32 => kResultOk as i32,
            SymbolicSampleSizes_::kSample64 => kNotImplemented as i32,
            _ => kInvalidArgument,
        }
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        if EXTRA_LATENCY.load(Ordering::Acquire) {
            64
        } else {
            0
        }
    }

    unsafe fn setupProcessing(&self, _setup: *mut ProcessSetup) -> tresult {
        self.set_up.store(true, Ordering::Relaxed);
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let process_data = &*data;

        if let Some(param_changes) = ComRef::from_raw(process_data.inputParameterChanges) {
            let param_count = param_changes.getParameterCount();
            for param_index in 0..param_count {
                if let Some(param_queue) =
                    ComRef::from_raw(param_changes.getParameterData(param_index))
                {
                    let param_id = param_queue.getParameterId();
                    let point_count = param_queue.getPointCount();

                    match param_id {
                        0 => {
                            let mut sample_offset = 0;
                            let mut value = 0.0;
                            let result = param_queue.getPoint(
                                point_count - 1,
                                &mut sample_offset,
                                &mut value,
                            );

                            if result == kResultTrue {
                                self.gain.store(value.to_bits(), Ordering::Relaxed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let gain = f64::from_bits(self.gain.load(Ordering::Relaxed)) as f32;

        let num_samples = process_data.numSamples as usize;

        if !(1..=2).contains(&process_data.numInputs) || process_data.numOutputs != 1 {
            return kResultOk;
        }

        let input_buses =
            slice::from_raw_parts(process_data.inputs, process_data.numInputs as usize);
        let output_buses =
            slice::from_raw_parts(process_data.outputs, process_data.numOutputs as usize);

        let channels = self.channels;
        if input_buses[0].numChannels != channels || output_buses[0].numChannels != channels {
            return kResultOk;
        }

        let input_channels = slice::from_raw_parts(
            input_buses[0].__field0.channelBuffers32,
            input_buses[0].numChannels as usize,
        );
        let output_channels = slice::from_raw_parts(
            output_buses[0].__field0.channelBuffers32,
            output_buses[0].numChannels as usize,
        );

        // The sidechain, when the host activated it at full width.
        let side_channels = input_buses
            .get(1)
            .filter(|bus| bus.numChannels == channels)
            .map(|bus| slice::from_raw_parts(bus.__field0.channelBuffers32, channels as usize));

        for (index, (&input, &output)) in input_channels.iter().zip(output_channels).enumerate() {
            let input = slice::from_raw_parts(input, num_samples);
            let output = slice::from_raw_parts_mut(output, num_samples);
            if index == 0 && input.first().is_some_and(|&x| x >= SLOW_BLOCK) {
                std::thread::sleep(SLOW_BLOCK_TIME);
            }
            let side = side_channels.map(|side| slice::from_raw_parts(side[index], num_samples));
            for i in 0..num_samples {
                output[i] = gain * input[i] + side.map_or(0.0, |side| side[i]);
            }
        }

        kResultOk
    }

    unsafe fn getTailSamples(&self) -> u32 {
        0
    }
}

impl IProcessContextRequirementsTrait for GainProcessor {
    unsafe fn getProcessContextRequirements(&self) -> u32 {
        0
    }
}

struct GainController {
    gain: Cell<f64>,
    handler: std::cell::RefCell<Option<vst3::ComPtr<IComponentHandler>>>,
}

impl Class for GainController {
    type Interfaces = (IEditController,);
}

impl GainController {
    const CID: TUID = uid(0x1BA8A477, 0xEE0A4A2D, 0x80F50D14, 0x13D2EAA0);

    fn new() -> GainController {
        GainController {
            gain: Cell::new(1.0),
            handler: std::cell::RefCell::new(None),
        }
    }
}

impl IPluginBaseTrait for GainController {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for GainController {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        match read_gain(state) {
            Some(gain) => {
                self.gain.set(gain);
                kResultOk
            }
            None => kResultFalse,
        }
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> i32 {
        1
    }

    unsafe fn getParameterInfo(&self, param_index: i32, info: *mut ParameterInfo) -> tresult {
        match param_index {
            0 => {
                let info = &mut *info;

                info.id = 0;
                copy_wstring("Gain", &mut info.title);
                copy_wstring("Gain", &mut info.shortTitle);
                copy_wstring("dB", &mut info.units);
                info.stepCount = 0;
                info.defaultNormalizedValue = 1.0;
                info.unitId = 0;
                info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate as i32;

                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn getParamStringByValue(
        &self,
        id: u32,
        value_normalized: f64,
        string: *mut String128,
    ) -> tresult {
        let slice = unsafe { &mut *string };

        match id {
            // OverDAW: the gain in decibels, as real plug-ins show it.
            0 => {
                let display = if value_normalized > 0.0 {
                    format!("{:.1}", 20.0 * value_normalized.log10())
                } else {
                    "-inf".to_owned()
                };
                copy_wstring(&display, slice);
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn getParamValueByString(
        &self,
        id: u32,
        string: *mut TChar,
        value_normalized: *mut f64,
    ) -> tresult {
        match id {
            0 => {
                let len = len_wstring(string as *const TChar);
                if let Ok(string) =
                    String::from_utf16(slice::from_raw_parts(string as *const u16, len))
                {
                    if let Ok(db) = f64::from_str(&string) {
                        *value_normalized = 10f64.powf(db / 20.0).clamp(0.0, 1.0);
                        return kResultOk;
                    }
                }
                kInvalidArgument
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: u32, value_normalized: f64) -> f64 {
        match id {
            0 => value_normalized,
            _ => 0.0,
        }
    }

    unsafe fn plainParamToNormalized(&self, id: u32, plain_value: f64) -> f64 {
        match id {
            0 => plain_value,
            _ => 0.0,
        }
    }

    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        match id {
            0 => self.gain.get(),
            _ => 0.0,
        }
    }

    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        match id {
            0 => {
                self.gain.set(value);
                if let Some(handler) = self.handler.borrow().as_ref() {
                    if value == 0.375 && !AUX_REMOVED.swap(true, Ordering::AcqRel) {
                        handler.restartComponent(RestartFlags_::kIoChanged);
                    }
                    if value == 0.625 && !EXTRA_LATENCY.swap(true, Ordering::AcqRel) {
                        handler.restartComponent(RestartFlags_::kLatencyChanged);
                    }
                }
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        *self.handler.borrow_mut() = ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        kResultOk
    }

    unsafe fn createView(&self, name: *const c_char) -> *mut IPlugView {
        #[cfg(target_os = "linux")]
        if !name.is_null() && std::ffi::CStr::from_ptr(name).to_bytes() == b"editor" {
            return view::GainView::create(self.handler.borrow().clone());
        }
        let _ = name;
        ptr::null_mut()
    }
}

struct Factory {}

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        let info = &mut *info;

        copy_cstring("Vendor", &mut info.vendor);
        copy_cstring("https://example.com", &mut info.url);
        copy_cstring("someone@example.com", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;

        kResultOk
    }

    unsafe fn countClasses(&self) -> i32 {
        3
    }

    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        match index {
            0 => {
                let info = &mut *info;
                info.cid = GainProcessor::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Audio Module Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            1 => {
                let info = &mut *info;
                info.cid = GainController::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Component Controller Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            2 => {
                let info = &mut *info;
                info.cid = GainProcessor::MONO_CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Audio Module Class", &mut info.category);
                copy_cstring(MONO_NAME, &mut info.name);

                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let instance = match *(cid as *const TUID) {
            GainProcessor::CID => Some(
                ComWrapper::new(GainProcessor::new(2))
                    .to_com_ptr::<FUnknown>()
                    .unwrap(),
            ),
            GainProcessor::MONO_CID => Some(
                ComWrapper::new(GainProcessor::new(1))
                    .to_com_ptr::<FUnknown>()
                    .unwrap(),
            ),
            GainController::CID => Some(
                ComWrapper::new(GainController::new())
                    .to_com_ptr::<FUnknown>()
                    .unwrap(),
            ),
            _ => None,
        };

        if let Some(instance) = instance {
            let ptr = instance.as_ptr();
            ((*(*ptr).vtbl).queryInterface)(ptr, iid as *mut TUID, obj)
        } else {
            kInvalidArgument
        }
    }
}

#[cfg(target_os = "windows")]
#[unsafe(no_mangle)]
extern "system" fn InitDll() -> bool {
    true
}

#[cfg(target_os = "windows")]
#[unsafe(no_mangle)]
extern "system" fn ExitDll() -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn BundleEntry(_bundle_ref: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "system" fn BundleExit() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "system" fn ModuleEntry(_library_handle: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "system" fn ModuleExit() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory {})
        .to_com_ptr::<IPluginFactory>()
        .unwrap()
        .into_raw()
}

/// OverDAW addition: an X11 view that draws nothing. Once attached it starts
/// a timer through the host's `IRunLoop`, found on its frame, and on the
/// first tick turns the gain to 0.5 through the component handler, as a user
/// dragging a knob would.
#[cfg(target_os = "linux")]
mod view {
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, c_void};

    use vst3::Steinberg::Linux::{IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
    use vst3::Steinberg::Vst::{IComponentHandler, IComponentHandlerTrait};
    use vst3::Steinberg::*;
    use vst3::{Class, ComPtr, ComRef, ComWrapper};

    struct Knob {
        handler: Option<ComPtr<IComponentHandler>>,
        turned: Cell<bool>,
    }

    impl Class for Knob {
        type Interfaces = (ITimerHandler,);
    }

    impl ITimerHandlerTrait for Knob {
        unsafe fn onTimer(&self) {
            if self.turned.replace(true) {
                return;
            }
            if let Some(handler) = &self.handler {
                handler.beginEdit(0);
                handler.performEdit(0, 0.5);
                handler.endEdit(0);
            }
        }
    }

    pub struct GainView {
        handler: Option<ComPtr<IComponentHandler>>,
        frame: RefCell<Option<ComPtr<IPlugFrame>>>,
        timer: RefCell<Option<(ComPtr<IRunLoop>, ComWrapper<Knob>)>>,
    }

    impl Class for GainView {
        type Interfaces = (IPlugView,);
    }

    impl GainView {
        pub fn create(handler: Option<ComPtr<IComponentHandler>>) -> *mut IPlugView {
            ComWrapper::new(GainView {
                handler,
                frame: RefCell::new(None),
                timer: RefCell::new(None),
            })
            .to_com_ptr::<IPlugView>()
            .map_or(std::ptr::null_mut(), |view| view.into_raw())
        }
    }

    impl IPlugViewTrait for GainView {
        unsafe fn isPlatformTypeSupported(&self, kind: FIDString) -> tresult {
            if !kind.is_null()
                && CStr::from_ptr(kind) == CStr::from_ptr(kPlatformTypeX11EmbedWindowID)
            {
                kResultOk
            } else {
                kResultFalse
            }
        }

        unsafe fn attached(&self, parent: *mut c_void, kind: FIDString) -> tresult {
            if parent.is_null() || self.isPlatformTypeSupported(kind) != kResultOk {
                return kResultFalse;
            }
            let Some(run_loop) = self
                .frame
                .borrow()
                .as_ref()
                .and_then(|f| f.cast::<IRunLoop>())
            else {
                return kResultFalse;
            };
            let knob = ComWrapper::new(Knob {
                handler: self.handler.clone(),
                turned: Cell::new(false),
            });
            let Some(timer) = knob.to_com_ptr::<ITimerHandler>() else {
                return kResultFalse;
            };
            if run_loop.registerTimer(timer.as_ptr(), 10) != kResultOk {
                return kResultFalse;
            }
            *self.timer.borrow_mut() = Some((run_loop, knob));
            kResultOk
        }

        unsafe fn removed(&self) -> tresult {
            if let Some((run_loop, knob)) = self.timer.borrow_mut().take() {
                if let Some(timer) = knob.to_com_ptr::<ITimerHandler>() {
                    run_loop.unregisterTimer(timer.as_ptr());
                }
            }
            kResultOk
        }

        unsafe fn onWheel(&self, _distance: f32) -> tresult {
            kResultFalse
        }

        unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultFalse
        }

        unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultFalse
        }

        unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
            if size.is_null() {
                return kInvalidArgument;
            }
            *size = ViewRect {
                left: 0,
                top: 0,
                right: 300,
                bottom: 120,
            };
            kResultOk
        }

        unsafe fn onSize(&self, _size: *mut ViewRect) -> tresult {
            kResultOk
        }

        unsafe fn onFocus(&self, _state: TBool) -> tresult {
            kResultOk
        }

        unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
            *self.frame.borrow_mut() = ComRef::from_raw(frame).map(|f| f.to_com_ptr());
            kResultOk
        }

        unsafe fn canResize(&self) -> tresult {
            kResultFalse
        }

        unsafe fn checkSizeConstraint(&self, _rect: *mut ViewRect) -> tresult {
            kResultOk
        }
    }
}
