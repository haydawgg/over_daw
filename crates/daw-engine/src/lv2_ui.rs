//! LV2 plug-in editors (`ui:X11UI`) in `overdaw-plugin-host`.
//!
//! The DSP instance lives on the protocol thread (`lv2_host.rs`); the
//! editor lives on the main thread, embedded in the child's X11 window
//! (`child_editor.rs`). They meet in [`UiShared`]: the DSP publishes every
//! control port's value after each block, and the editor's knob moves queue
//! up for the next block. Atom messages (`atom:eventTransfer`) travel in
//! two preallocated byte rings, [`UiAtoms`] and [`DspAtoms`]: the editor's
//! writes become events in the DSP's atom input on the next block, and the
//! events the DSP writes to its atom outputs reach the editor at its next
//! idle. Gtk and Qt UIs would need suil's wrappers; those plug-ins keep the
//! generic controls.
//!
//! The host side of the LV2 UI ABI (`lv2/ui/ui.h`) is declared here; only
//! the handful of structs a host fills in are needed.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const UI_PREFIX: &str = "http://lv2plug.in/ns/extensions/ui#";
pub(crate) const X11_UI: &str = "http://lv2plug.in/ns/extensions/ui#X11UI";
const URID_MAP: &str = "http://lv2plug.in/ns/ext/urid#map";
const URID_UNMAP: &str = "http://lv2plug.in/ns/ext/urid#unmap";
const INSTANCE_ACCESS: &str = "http://lv2plug.in/ns/ext/instance-access";
const OPTIONS: &str = "http://lv2plug.in/ns/ext/options#options";
const ATOM_FLOAT: &CStr = c"http://lv2plug.in/ns/ext/atom#Float";
const PARAM_SAMPLE_RATE: &CStr = c"http://lv2plug.in/ns/ext/parameters#sampleRate";
const UI_UPDATE_RATE: &CStr = c"http://lv2plug.in/ns/extensions/ui#updateRate";
const UI_SCALE_FACTOR: &CStr = c"http://lv2plug.in/ns/extensions/ui#scaleFactor";
pub(crate) const EVENT_TRANSFER: &CStr = c"http://lv2plug.in/ns/ext/atom#eventTransfer";

/// Features an X11 UI may require that this host provides.
pub(crate) fn supported_ui_feature(uri: &str) -> bool {
    matches!(uri, URID_MAP | URID_UNMAP | INSTANCE_ACCESS | OPTIONS)
        || uri.strip_prefix(UI_PREFIX).is_some_and(|name| {
            matches!(
                name,
                "parent"
                    | "resize"
                    | "idleInterface"
                    | "portMap"
                    | "noUserResize"
                    | "fixedSize"
                    | "makeResident"
                    | "makeSONameResident"
            )
        })
}

/// What the DSP and its editor share.
pub(crate) struct UiShared {
    /// Each port's latest value as `f32` bits; only control ports are used.
    pub(crate) values: Vec<AtomicU32>,
    /// Which ports are control ports (inputs or outputs).
    pub(crate) is_control: Vec<bool>,
    /// Control values the editor wrote, for the next block.
    pub(crate) edits: Mutex<Vec<(u32, f32)>>,
    /// Which ports are atom inputs the editor may send messages to.
    pub(crate) is_atom_input: Vec<bool>,
    /// An editor is open: the DSP forwards its atom output events.
    pub(crate) open: AtomicBool,
}

impl UiShared {
    pub(crate) fn new(is_control: Vec<bool>, is_atom_input: Vec<bool>) -> Self {
        Self {
            values: is_control.iter().map(|_| AtomicU32::new(0)).collect(),
            is_control,
            edits: Mutex::new(Vec::new()),
            is_atom_input,
            open: AtomicBool::new(false),
        }
    }

    pub(crate) fn publish(&self, port: u32, value: f32) {
        if let Some(slot) = self.values.get(port as usize) {
            slot.store(value.to_bits(), Ordering::Release);
        }
    }

    fn is_atom_input(&self, port: u32) -> bool {
        self.is_atom_input
            .get(port as usize)
            .copied()
            .unwrap_or(false)
    }
}

/// Bytes before each message in an atom ring: port, atom type and body size.
const FRAME_HEADER: usize = 12;

/// Queues one atom message. Returns false, dropping it, when the ring has
/// no room; it never blocks or allocates, so the audio thread may call it.
pub(crate) fn push_atom(
    ring: &mut rtrb::Producer<u8>,
    port: u32,
    atom_type: u32,
    body: &[u8],
) -> bool {
    let Ok(size) = u32::try_from(body.len()) else {
        return false;
    };
    let Ok(chunk) = ring.write_chunk_uninit(FRAME_HEADER + body.len()) else {
        return false;
    };
    let mut header = [0_u8; FRAME_HEADER];
    header[..4].copy_from_slice(&port.to_le_bytes());
    header[4..8].copy_from_slice(&atom_type.to_le_bytes());
    header[8..].copy_from_slice(&size.to_le_bytes());
    chunk.fill_from_iter(header.into_iter().chain(body.iter().copied()));
    true
}

/// Takes the next whole atom message off `ring`. `body` receives its bytes
/// (`[first, second]` when they wrap around the ring's end); the closure
/// gets the port, the atom type and the body.
pub(crate) fn pop_atom<R>(
    ring: &mut rtrb::Consumer<u8>,
    body: impl FnOnce(u32, u32, [&[u8]; 2]) -> R,
) -> Option<R> {
    let mut header = [0_u8; FRAME_HEADER];
    {
        let chunk = ring.read_chunk(FRAME_HEADER).ok()?;
        let (first, second) = chunk.as_slices();
        header[..first.len()].copy_from_slice(first);
        header[first.len()..].copy_from_slice(second);
        chunk.commit_all();
    }
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().expect("4 bytes"));
    let (port, atom_type, size) = (word(0), word(4), word(8) as usize);
    // A producer commits a whole message at once, so its body is there.
    let chunk = ring.read_chunk(size).ok()?;
    let (first, second) = chunk.as_slices();
    let result = body(port, atom_type, [first, second]);
    chunk.commit_all();
    Some(result)
}

/// The editor's ends of the atom rings.
pub(crate) struct UiAtoms {
    pub(crate) to_dsp: rtrb::Producer<u8>,
    pub(crate) from_dsp: rtrb::Consumer<u8>,
}

/// The DSP's ends of the atom rings.
pub(crate) struct DspAtoms {
    pub(crate) from_ui: rtrb::Consumer<u8>,
    pub(crate) to_ui: rtrb::Producer<u8>,
}

/// A pair of atom rings: `to_dsp` bytes from the editor, `to_ui` bytes from
/// the DSP.
pub(crate) fn atom_rings(to_dsp: usize, to_ui: usize) -> (UiAtoms, DspAtoms) {
    let (ui_to_dsp, dsp_from_ui) = rtrb::RingBuffer::new(to_dsp);
    let (dsp_to_ui, ui_from_dsp) = rtrb::RingBuffer::new(to_ui);
    (
        UiAtoms {
            to_dsp: ui_to_dsp,
            from_dsp: ui_from_dsp,
        },
        DspAtoms {
            from_ui: dsp_from_ui,
            to_ui: dsp_to_ui,
        },
    )
}

/// What the main thread needs to show an LV2 plug-in's editor.
pub(crate) struct Lv2UiSpec {
    pub(crate) plugin_uri: CString,
    pub(crate) ui_uri: CString,
    /// The UI bundle directory, with a trailing slash.
    pub(crate) bundle_path: CString,
    pub(crate) binary: PathBuf,
    /// The plug-in's features: the editor must use the same URID map.
    pub(crate) features: Arc<livi::Features>,
    /// The DSP's `LV2_Handle`, when the UI asks for instance access.
    pub(crate) instance_handle: Option<usize>,
    pub(crate) shared: Arc<UiShared>,
    /// The editor's ends of the atom rings, when the plug-in has atom ports.
    /// Only the main thread locks it.
    pub(crate) atoms: Option<Arc<Mutex<UiAtoms>>>,
    /// `(symbol, index)` of every port, for `ui:portMap`.
    pub(crate) port_symbols: Vec<(CString, u32)>,
    pub(crate) sample_rate: f32,
    pub(crate) resizable: bool,
}

// SAFETY: the instance handle is an opaque address handed to the plug-in's
// own UI, which LV2 lets call into its DSP from the UI thread.
unsafe impl Send for Lv2UiSpec {}

impl Lv2UiSpec {
    /// The window's size before the editor says what it wants.
    pub(crate) fn initial_size(&self) -> (u32, u32) {
        (480, 320)
    }

    pub(crate) fn resizable(&self) -> bool {
        self.resizable
    }
}

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

type WriteFunction = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            *const UiDescriptor,
            *const c_char,
            *const c_char,
            WriteFunction,
            *mut c_void,
            *mut *mut c_void,
            *const *const Feature,
        ) -> *mut c_void,
    >,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    port_event: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct UiResize {
    handle: *mut c_void,
    ui_resize: Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> i32>,
}

#[repr(C)]
struct UiIdle {
    idle: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

#[repr(C)]
struct UiPortMap {
    handle: *mut c_void,
    port_index: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> u32>,
}

#[repr(C)]
struct OptionsOption {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    type_: u32,
    value: *const c_void,
}

/// `LV2UI_INVALID_PORT_INDEX`.
const INVALID_PORT: u32 = u32::MAX;

/// Host state the editor's callbacks reach through their handle.
struct HostContext {
    shared: Arc<UiShared>,
    /// Values last sent to or received from the editor, per port.
    last: Vec<u32>,
    resize_request: Option<(u32, u32)>,
    port_symbols: Vec<(CString, u32)>,
    atoms: Option<Arc<Mutex<UiAtoms>>>,
    /// The URID of `atom:eventTransfer`.
    event_transfer: u32,
}

/// An `LV2_Atom` header.
const ATOM_HEADER: usize = 8;

unsafe extern "C" fn write_port(
    controller: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    if controller.is_null() || buffer.is_null() {
        return;
    }
    // SAFETY: `controller` is the HostContext this module passed at
    // instantiate; the UI calls back on the main thread that owns it.
    let context = unsafe { &mut *controller.cast::<HostContext>() };
    if protocol != 0 {
        if protocol == context.event_transfer {
            // SAFETY: eventTransfer means `buffer` holds `size` bytes: an
            // LV2_Atom header and its body.
            unsafe { send_atom(context, port, size as usize, buffer.cast()) };
        }
        return;
    }
    if size != 4 {
        return;
    }
    if !context
        .shared
        .is_control
        .get(port as usize)
        .copied()
        .unwrap_or(false)
    {
        return;
    }
    // SAFETY: protocol 0 means `buffer` holds one float.
    let value = unsafe { buffer.cast::<f32>().read_unaligned() };
    if !value.is_finite() {
        return;
    }
    context.last[port as usize] = value.to_bits();
    if let Ok(mut edits) = context.shared.edits.lock() {
        // Keep only the newest value of a port the user is dragging.
        edits.retain(|&(known, _)| known != port);
        edits.push((port, value));
    }
}

/// Queues an atom the editor wrote to an atom input port for the DSP.
///
/// # Safety
/// `atom` must point to `size` readable bytes.
unsafe fn send_atom(context: &HostContext, port: u32, size: usize, atom: *const u8) {
    if size < ATOM_HEADER || !context.shared.is_atom_input(port) {
        return;
    }
    let Some(atoms) = &context.atoms else {
        return;
    };
    // SAFETY: the caller vouches for `size` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(atom, size) };
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
    let (body_size, atom_type) = (word(0) as usize, word(4));
    let Some(body) = bytes.get(ATOM_HEADER..ATOM_HEADER + body_size) else {
        return;
    };
    if let Ok(mut atoms) = atoms.lock() {
        push_atom(&mut atoms.to_dsp, port, atom_type, body);
    }
}

unsafe extern "C" fn request_resize(handle: *mut c_void, width: i32, height: i32) -> i32 {
    if handle.is_null() || width <= 0 || height <= 0 {
        return 1;
    }
    // SAFETY: as in `write_port`.
    let context = unsafe { &mut *handle.cast::<HostContext>() };
    context.resize_request = Some((width as u32, height as u32));
    0
}

unsafe extern "C" fn port_index(handle: *mut c_void, symbol: *const c_char) -> u32 {
    if handle.is_null() || symbol.is_null() {
        return INVALID_PORT;
    }
    // SAFETY: as in `write_port`; `symbol` is a NUL-terminated string.
    let (context, symbol) = unsafe { (&*handle.cast::<HostContext>(), CStr::from_ptr(symbol)) };
    context
        .port_symbols
        .iter()
        .find(|(known, _)| known.as_c_str() == symbol)
        .map_or(INVALID_PORT, |&(_, index)| index)
}

/// An open LV2 editor, embedded in the child's window.
pub(crate) struct Lv2Ui {
    descriptor: *const UiDescriptor,
    handle: *mut c_void,
    widget: u32,
    idle: *const UiIdle,
    resize: *const UiResize,
    context: Box<HostContext>,
    resizable: bool,
    // Kept alive for the editor's lifetime: it may hold these pointers.
    _features: Box<[Feature]>,
    _feature_ptrs: Box<[*const Feature]>,
    _resize_feature: Box<UiResize>,
    _port_map: Box<UiPortMap>,
    _options: Box<[OptionsOption]>,
    _option_values: Box<[f32; 3]>,
    _features_owner: Arc<livi::Features>,
    /// Holds one atom (header and body) for `port_event`, 8-byte aligned.
    atom_buffer: Vec<u64>,
}

impl Lv2Ui {
    /// Loads the UI binary and embeds the editor in `window`.
    pub(crate) fn instantiate(spec: &Lv2UiSpec, window: u32) -> Result<Self, String> {
        let descriptor = find_descriptor(spec)?;
        let mut context = Box::new(HostContext {
            shared: Arc::clone(&spec.shared),
            last: vec![f32::NAN.to_bits(); spec.shared.values.len()],
            resize_request: None,
            port_symbols: spec.port_symbols.clone(),
            atoms: spec.atoms.clone(),
            event_transfer: spec.features.urid(EVENT_TRANSFER),
        });
        let context_ptr: *mut HostContext = &mut *context;
        // Drop what the DSP sent for an earlier editor, then start
        // listening: an editor asks for what it needs once it is up.
        if let Some(atoms) = &spec.atoms
            && let Ok(mut atoms) = atoms.lock()
        {
            let stale = atoms.from_dsp.slots();
            if let Ok(chunk) = atoms.from_dsp.read_chunk(stale) {
                chunk.commit_all();
            }
        }
        spec.shared.open.store(true, Ordering::Release);

        // The URID map and unmap features come first in livi's list.
        let dummy = lv2_raw::LV2Feature {
            uri: c"urn:overdaw:unused".as_ptr(),
            data: std::ptr::null_mut(),
        };
        let urid: Vec<*const lv2_raw::LV2Feature> = spec
            .features
            .iter_features(&dummy)
            .take(2)
            .map(std::ptr::from_ref)
            .collect();

        let mut resize_feature = Box::new(UiResize {
            handle: context_ptr.cast(),
            ui_resize: Some(request_resize),
        });
        let mut port_map = Box::new(UiPortMap {
            handle: context_ptr.cast(),
            port_index: Some(port_index),
        });
        let option_values = Box::new([spec.sample_rate, 30.0, 1.0]);
        let float = spec.features.urid(ATOM_FLOAT);
        let option = |key: &CStr, value: &f32| OptionsOption {
            context: 0,
            subject: 0,
            key: spec.features.urid(key),
            size: 4,
            type_: float,
            value: std::ptr::from_ref(value).cast(),
        };
        let options: Box<[OptionsOption]> = Box::new([
            option(PARAM_SAMPLE_RATE, &option_values[0]),
            option(UI_UPDATE_RATE, &option_values[1]),
            option(UI_SCALE_FACTOR, &option_values[2]),
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                type_: 0,
                value: std::ptr::null(),
            },
        ]);
        let mut features = vec![
            Feature {
                uri: c"http://lv2plug.in/ns/extensions/ui#parent".as_ptr(),
                data: window as usize as *mut c_void,
            },
            Feature {
                uri: c"http://lv2plug.in/ns/extensions/ui#resize".as_ptr(),
                data: (&mut *resize_feature as *mut UiResize).cast(),
            },
            Feature {
                uri: c"http://lv2plug.in/ns/extensions/ui#idleInterface".as_ptr(),
                data: std::ptr::null_mut(),
            },
            Feature {
                uri: c"http://lv2plug.in/ns/extensions/ui#portMap".as_ptr(),
                data: (&mut *port_map as *mut UiPortMap).cast(),
            },
            Feature {
                uri: c"http://lv2plug.in/ns/ext/options#options".as_ptr(),
                data: options.as_ptr().cast_mut().cast(),
            },
        ];
        if let Some(handle) = spec.instance_handle {
            features.push(Feature {
                uri: c"http://lv2plug.in/ns/ext/instance-access".as_ptr(),
                data: handle as *mut c_void,
            });
        }
        let features = features.into_boxed_slice();
        let mut feature_ptrs: Vec<*const Feature> = urid
            .iter()
            .map(|&feature| feature.cast::<Feature>())
            .chain(features.iter().map(std::ptr::from_ref))
            .collect();
        feature_ptrs.push(std::ptr::null());
        let feature_ptrs = feature_ptrs.into_boxed_slice();

        let mut widget: *mut c_void = std::ptr::null_mut();
        // SAFETY: `descriptor` came from the UI library's own descriptor
        // function and outlives this call (the library stays loaded). Every
        // pointer passed lives in `Self` for as long as the editor does.
        let handle = unsafe {
            let instantiate = (*descriptor)
                .instantiate
                .ok_or_else(|| "the LV2 editor cannot be created".to_owned())?;
            instantiate(
                descriptor,
                spec.plugin_uri.as_ptr(),
                spec.bundle_path.as_ptr(),
                write_port,
                context_ptr.cast(),
                &mut widget,
                feature_ptrs.as_ptr(),
            )
        };
        if handle.is_null() {
            spec.shared.open.store(false, Ordering::Release);
            return Err("the LV2 editor failed to start".to_owned());
        }
        let extension = |uri: &CStr| -> *const c_void {
            // SAFETY: extension_data takes a URI and returns a static
            // interface or null.
            unsafe {
                (*descriptor)
                    .extension_data
                    .map_or(std::ptr::null(), |get| get(uri.as_ptr()))
            }
        };
        let idle = extension(c"http://lv2plug.in/ns/extensions/ui#idleInterface").cast();
        let resize = extension(c"http://lv2plug.in/ns/extensions/ui#resize").cast();
        let mut ui = Self {
            descriptor,
            handle,
            widget: widget as usize as u32,
            idle,
            resize,
            context,
            resizable: spec.resizable,
            _features: features,
            _feature_ptrs: feature_ptrs,
            _resize_feature: resize_feature,
            _port_map: port_map,
            _options: options,
            _option_values: option_values,
            _features_owner: Arc::clone(&spec.features),
            atom_buffer: Vec::new(),
        };
        ui.send_port_values();
        Ok(ui)
    }

    /// The size the editor asked for while starting, if it did.
    pub(crate) fn size(&mut self) -> Option<(u32, u32)> {
        self.context.resize_request.take()
    }

    /// The editor's own X11 window inside ours.
    pub(crate) fn widget(&self) -> u32 {
        self.widget
    }

    pub(crate) fn resizable(&self) -> bool {
        self.resizable
    }

    /// The user resized the host window.
    pub(crate) fn host_resized(&mut self, width: u32, height: u32) {
        if !self.resizable || self.resize.is_null() {
            return;
        }
        // SAFETY: `resize` is the UI's own `ui:resize` interface.
        unsafe {
            if let Some(resize) = (*self.resize).ui_resize {
                resize(self.handle, width as i32, height as i32);
            }
        }
    }

    /// A size the editor asked for since the last call.
    pub(crate) fn take_resize_request(&mut self) -> Option<(u32, u32)> {
        self.context.resize_request.take()
    }

    /// Sends the editor any control values that changed.
    fn send_port_values(&mut self) {
        // SAFETY: `descriptor` stays valid while the library is loaded.
        let Some(port_event) = (unsafe { (*self.descriptor).port_event }) else {
            return;
        };
        for (port, slot) in self.context.shared.values.iter().enumerate() {
            if !self.context.shared.is_control[port] {
                continue;
            }
            let bits = slot.load(Ordering::Acquire);
            if bits == self.context.last[port] {
                continue;
            }
            self.context.last[port] = bits;
            let value = f32::from_bits(bits);
            // SAFETY: format 0 is a float control value; `value` lives for
            // the call.
            unsafe {
                port_event(
                    self.handle,
                    port as u32,
                    4,
                    0,
                    std::ptr::from_ref(&value).cast(),
                );
            }
        }
    }

    /// Hands the editor the atom events the DSP sent since the last idle.
    fn send_atoms(&mut self) {
        // SAFETY: `descriptor` stays valid while the library is loaded.
        let Some(port_event) = (unsafe { (*self.descriptor).port_event }) else {
            return;
        };
        let Some(atoms) = self.context.atoms.clone() else {
            return;
        };
        let Ok(mut atoms) = atoms.lock() else {
            return;
        };
        let event_transfer = self.context.event_transfer;
        let buffer = &mut self.atom_buffer;
        while let Some((port, size)) = pop_atom(&mut atoms.from_dsp, |port, atom_type, body| {
            let size = ATOM_HEADER + body[0].len() + body[1].len();
            buffer.clear();
            buffer.resize(size.div_ceil(8), 0);
            // SAFETY: `buffer` holds at least `size` bytes.
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), size) };
            bytes[..4].copy_from_slice(&((size - ATOM_HEADER) as u32).to_le_bytes());
            bytes[4..8].copy_from_slice(&atom_type.to_le_bytes());
            let (first, second) = bytes[ATOM_HEADER..].split_at_mut(body[0].len());
            first.copy_from_slice(body[0]);
            second.copy_from_slice(body[1]);
            (port, size)
        }) {
            // SAFETY: eventTransfer hands the editor one LV2_Atom of `size`
            // bytes, which lives for the call.
            unsafe {
                port_event(
                    self.handle,
                    port,
                    size as u32,
                    event_transfer,
                    buffer.as_ptr().cast(),
                );
            }
        }
    }

    /// Updates the editor and lets it run. Returns false once the editor
    /// says it closed.
    pub(crate) fn idle(&mut self) -> bool {
        self.send_port_values();
        self.send_atoms();
        if self.idle.is_null() {
            return true;
        }
        // SAFETY: `idle` is the UI's own idle interface.
        unsafe {
            match (*self.idle).idle {
                Some(idle) => idle(self.handle) == 0,
                None => true,
            }
        }
    }
}

impl Drop for Lv2Ui {
    fn drop(&mut self) {
        self.context.shared.open.store(false, Ordering::Release);
        // The library stays loaded: unloading UI toolkits that registered
        // atexit handlers or threads is a common crash.
        // SAFETY: `handle` came from this descriptor's instantiate.
        unsafe {
            if let Some(cleanup) = (*self.descriptor).cleanup {
                cleanup(self.handle);
            }
        }
    }
}

/// Opens the UI library and finds the descriptor for `spec.ui_uri`.
fn find_descriptor(spec: &Lv2UiSpec) -> Result<*const UiDescriptor, String> {
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(spec.binary.as_os_str().as_bytes())
        .map_err(|_| "bad LV2 editor path".to_owned())?;
    // SAFETY: dlopen takes a NUL-terminated path. The handle is never closed.
    let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if library.is_null() {
        // SAFETY: dlerror returns null or a NUL-terminated message.
        let reason = unsafe {
            let message = libc::dlerror();
            if message.is_null() {
                "unknown error".to_owned()
            } else {
                CStr::from_ptr(message).to_string_lossy().into_owned()
            }
        };
        return Err(format!("could not load the LV2 editor: {reason}"));
    }
    // SAFETY: looks up a symbol in a library this process loaded.
    let symbol = unsafe { libc::dlsym(library, c"lv2ui_descriptor".as_ptr()) };
    if symbol.is_null() {
        return Err("the LV2 editor library has no lv2ui_descriptor".to_owned());
    }
    // SAFETY: LV2 defines `lv2ui_descriptor` with exactly this signature.
    let descriptor_fn: unsafe extern "C" fn(u32) -> *const UiDescriptor =
        unsafe { std::mem::transmute(symbol) };
    for index in 0..1024 {
        // SAFETY: the function returns null past the last descriptor.
        let descriptor = unsafe { descriptor_fn(index) };
        if descriptor.is_null() {
            break;
        }
        // SAFETY: a descriptor's URI is a NUL-terminated string.
        let uri = unsafe { (*descriptor).uri };
        if !uri.is_null() && unsafe { CStr::from_ptr(uri) } == spec.ui_uri.as_c_str() {
            return Ok(descriptor);
        }
    }
    Err("the LV2 editor library does not provide this editor".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_editors_may_require_only_what_the_host_provides() {
        for uri in [
            URID_MAP,
            INSTANCE_ACCESS,
            "http://lv2plug.in/ns/extensions/ui#parent",
            "http://lv2plug.in/ns/extensions/ui#idleInterface",
        ] {
            assert!(supported_ui_feature(uri), "{uri}");
        }
        for uri in [
            "http://lv2plug.in/ns/ext/data-access",
            "http://lv2plug.in/ns/ext/log#log",
            "http://lv2plug.in/ns/extensions/ui#touch",
        ] {
            assert!(!supported_ui_feature(uri), "{uri}");
        }
    }

    #[test]
    fn editor_writes_queue_the_newest_value_per_control_port() {
        let shared = Arc::new(UiShared::new(vec![false, true], vec![true, false]));
        let mut context = HostContext {
            shared: Arc::clone(&shared),
            last: vec![0; 2],
            resize_request: None,
            port_symbols: vec![(c"gain".to_owned(), 1)],
            atoms: None,
            event_transfer: 99,
        };
        let controller = std::ptr::from_mut(&mut context).cast::<c_void>();
        for value in [0.25_f32, 0.5] {
            // SAFETY: a live context and float, as the UI would pass them.
            unsafe { write_port(controller, 1, 4, 0, std::ptr::from_ref(&value).cast()) };
        }
        let audio = 0.75_f32;
        // SAFETY: as above; port 0 is not a control port and is ignored.
        unsafe { write_port(controller, 0, 4, 0, std::ptr::from_ref(&audio).cast()) };
        assert_eq!(*shared.edits.lock().unwrap(), [(1, 0.5)]);
        // SAFETY: a live context and NUL-terminated symbol.
        assert_eq!(unsafe { port_index(controller, c"gain".as_ptr()) }, 1);
        assert_eq!(
            unsafe { port_index(controller, c"nope".as_ptr()) },
            INVALID_PORT
        );
    }
}
