//! Out-of-process CLAP hosting (Plan 7.4 Phase B, milestone 3).
//!
//! A thin `overdaw-plugin-host` binary (see `src/bin/`) loads one plug-in
//! instance and processes fixed-quantum audio blocks forwarded from the
//! DAW over stdin/stdout. The DAW side is the landed ring transport
//! (`plugin_isolation`): the audio thread talks only to the in-process
//! rings, a bridge thread (the transport's host processor) forwards
//! blocks to the child, and the child can crash or hang without taking
//! the DAW down — its node just hears silence (missed quanta) and is
//! marked crashed, ready to be reloaded.
//!
//! Protocol (little-endian, length-prefixed strings/blobs):
//! parent → child: `1` INIT, `6` BLOCK with sidechain, `7` BLOCK without,
//! `3` SAVE_STATE, `4` LOAD_STATE,
//! `5` SHUTDOWN, `8` EDITOR, `9` OFFLINE_TAIL. Child → parent: `101` INIT_OK,
//! `102` BLOCK_OUT, `103` STATE (u32::MAX length = error), `104` EDITOR_REPLY,
//! `105` TAIL (u32 frames), `255` ERROR.
//!
//! INIT_OK carries the plug-in latency and tail, then a [`ChildDescriptor`]
//! (audio port counts, sidechain, MIDI input, parameter list with units).
//! The DAW builds a child-only node from it for formats that must never
//! load in process (LV2, VST3 on Linux, see `docs/linux-plugins.md`).
//! Each BLOCK_OUT ends with status flags and the plug-in's latency now, so
//! delay compensation follows a plug-in that changes its latency.
//!
//! The child runs two threads: the protocol thread reads requests and runs
//! the audio, and the process's main thread owns everything the plug-in
//! formats confine to a main thread (CLAP and VST3 instances, state, timers)
//! and, on Linux, the plug-in's own editor in an X11 window
//! (see `child_main.rs`). The native bridge (Windows, macOS) uses its own
//! shared-memory protocol and hosts the editor as well.
//!
//! The same binary answers `overdaw-plugin-host --scan-lv2 <bundle>` with
//! one record per LV2 plug-in in the bundle (see [`run_lv2_scan`]).

use clack_host::events::{
    EventFlags, EventHeader,
    event_types::{TransportEvent, TransportFlags},
};
use clack_host::utils::{BeatTime, SecondsTime};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::child_main::{LoadReport, MainLink, MainRequest};
use crate::clap_host::{ClapAudioNode, ClapPluginRole, LoadedClapPlugin};
use crate::plugin_isolation::{HostProcessor, IsolatedClient, IsolationEvent};

/// Wire-format version exchanged in the INIT handshake. Bump it whenever
/// layouts or required behavior changes. V9 must deliver Program Change;
/// a V8 helper silently ignores it and renders the previous instrument.
/// V10 restarts a live CLAP plug-in inside the helper.
/// V11 can query the processed CLAP tail at the end of an offline bounce.
const CHILD_PROTOCOL_VERSION: u32 = 11;

const MSG_INIT: u8 = 1;
const MSG_BLOCK: u8 = 6; // Includes two sidechain planes, even for a silent key.
const MSG_BLOCK_NO_SIDECHAIN: u8 = 7;
const MSG_SAVE_STATE: u8 = 3;
const MSG_LOAD_STATE: u8 = 4;
const MSG_SHUTDOWN: u8 = 5;
/// Open (op 1, then a title) or close (op 0) the plug-in's own editor.
/// The child answers at once and opens the window in the background.
const MSG_EDITOR: u8 = 8;
const MSG_OFFLINE_TAIL: u8 = 9;
const MSG_INIT_OK: u8 = 101;
const MSG_BLOCK_OUT: u8 = 102;
const MSG_STATE: u8 = 103;
const MSG_EDITOR_REPLY: u8 = 104;
const MSG_TAIL: u8 = 105;
const MSG_ERROR: u8 = 255;
const MAX_STRING_BYTES: usize = 1 << 20;
const MAX_STATE_BYTES: usize = 1 << 26;
const INIT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const BLOCK_FLAG_PARAM_OUTPUT: u8 = 0x01;
const BLOCK_FLAG_PROCESS_FAILED: u8 = 0x02;
/// The child's editor window is opening or open.
const BLOCK_FLAG_EDITOR_OPEN: u8 = 0x04;
/// The child could not finish a restart its plug-in asked for (CLAP
/// `request_restart`, e.g. after a latency change): the activation failed,
/// or the plug-in came back with other ports than INIT_OK described. The
/// DAW captures its state and remounts the slot.
const BLOCK_FLAG_RESTART: u8 = 0x08;
/// INIT_OK capability bit: the child can show the plug-in's own editor.
const INIT_FLAG_HAS_EDITOR: u8 = 0x01;
/// Generous bounds for the INIT_OK descriptor (a malformed reply must not
/// make the parent allocate without limit).
const MAX_CHILD_PARAMS: usize = 1 << 14;
const MAX_PARAM_LABELS: usize = 1 << 10;
/// The longest unit template or value text kept, in bytes.
pub(crate) const MAX_PARAM_TEXT: usize = 64;
/// Longest an offline block may take, in milliseconds. 0 means no limit.
static OFFLINE_BLOCK_LIMIT_MS: AtomicU64 = AtomicU64::new(0);

/// Ends a plug-in helper that works on one offline block for longer than
/// `limit`, for every offline helper this process starts from now on. The
/// render then fails and names that plug-in, as after a crash. Without a
/// limit, offline rendering waits for as long as the plug-in takes.
pub fn limit_offline_blocks(limit: Duration) {
    let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
    OFFLINE_BLOCK_LIMIT_MS.store(ms, Ordering::Relaxed);
}

/// Times each block of an offline helper from another thread: the rendering
/// thread itself waits on the pipe and could not.
struct BlockClock {
    epoch: std::time::Instant,
    /// Milliseconds since `epoch` when the current block started, plus one.
    /// 0 between blocks.
    started: AtomicU64,
}

impl BlockClock {
    fn now(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX - 1)
    }

    /// Kills `child` when one block takes longer than `limit_ms`. The blocked
    /// read then ends, which marks the plug-in as crashed.
    fn watch(child: &Arc<Mutex<Option<std::process::Child>>>, limit_ms: u64) -> Option<Arc<Self>> {
        let clock = Arc::new(Self {
            epoch: std::time::Instant::now(),
            started: AtomicU64::new(0),
        });
        let (timer, child) = (Arc::downgrade(&clock), Arc::downgrade(child));
        std::thread::Builder::new()
            .name("plugin-host-clock".into())
            .spawn(move || {
                while let Some(clock) = timer.upgrade() {
                    let started = clock.started.load(Ordering::Acquire);
                    if started != 0 && clock.now().saturating_sub(started - 1) > limit_ms {
                        if let Some(child) = child.upgrade()
                            && let Ok(mut slot) = child.lock()
                            && let Some(child) = slot.as_mut()
                        {
                            let _ = child.kill();
                        }
                        return;
                    }
                    drop(clock);
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .ok()?;
        Some(clock)
    }
}

/// How long a bundle scan may take before the helper is killed.
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) fn write_u32(out: &mut impl Write, value: u32) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

pub(crate) fn write_u64(out: &mut impl Write, value: u64) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

pub(crate) fn write_len_prefixed(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write_u32(out, bytes.len() as u32)?;
    out.write_all(bytes)
}

pub(crate) fn read_exact_vec(input: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0_u8; len];
    input.read_exact(&mut buf)?;
    Ok(buf)
}

pub(crate) fn read_u32(input: &mut impl Read) -> std::io::Result<u32> {
    let mut buf = [0_u8; 4];
    input.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

pub(crate) fn read_u64(input: &mut impl Read) -> std::io::Result<u64> {
    let mut buf = [0_u8; 8];
    input.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

/// Serializes one [`IsolationEvent`] for the BLOCK message: offset, kind,
/// `a`, `b` (full `u32`s), the `f64` value, then the note-id presence byte
/// and the `u64` note id when present, then the channel presence byte and
/// the explicit channel when present. Parent and child are the same
/// build, so the format only has to round-trip losslessly — parameter IDs
/// above `i32::MAX`, `f64` precision, sequenced note IDs, and per-note
/// MIDI channels included.
fn write_isolation_event(out: &mut impl Write, event: &IsolationEvent) -> std::io::Result<()> {
    write_u32(out, event.sample_offset)?;
    write_u32(out, event.kind)?;
    write_u32(out, event.a)?;
    write_u32(out, event.b)?;
    out.write_all(&event.value.to_le_bytes())?;
    out.write_all(&[u8::from(event.note_id.is_some())])?;
    if let Some(note_id) = event.note_id {
        write_u64(out, note_id)?;
    }
    out.write_all(&[u8::from(event.channel.is_some())])?;
    if let Some(channel) = event.channel {
        out.write_all(&[channel])?;
    }
    Ok(())
}

/// Inverse of [`write_isolation_event`].
fn read_isolation_event(input: &mut impl Read) -> std::io::Result<IsolationEvent> {
    let sample_offset = read_u32(input)?;
    let kind = read_u32(input)?;
    let a = read_u32(input)?;
    let b = read_u32(input)?;
    let mut raw = [0_u8; 8];
    input.read_exact(&mut raw)?;
    let value = f64::from_le_bytes(raw);
    let mut flag = [0_u8; 1];
    input.read_exact(&mut flag)?;
    let note_id = if flag[0] != 0 {
        Some(read_u64(input)?)
    } else {
        None
    };
    let mut channel_flag = [0_u8; 1];
    input.read_exact(&mut channel_flag)?;
    let channel = if channel_flag[0] != 0 {
        let mut raw_channel = [0_u8; 1];
        input.read_exact(&mut raw_channel)?;
        Some(raw_channel[0])
    } else {
        None
    };
    Ok(IsolationEvent {
        sample_offset,
        kind,
        a,
        b,
        value,
        note_id,
        channel,
    })
}

pub(crate) fn write_transport(
    out: &mut impl Write,
    transport: Option<TransportEvent>,
) -> std::io::Result<()> {
    let Some(t) = transport else {
        return write_u32(out, u32::MAX);
    };
    write_u32(out, t.flags.bits())?;
    for value in [
        t.song_pos_beats.to_bits(),
        t.song_pos_seconds.to_bits(),
        t.loop_start_beats.to_bits(),
        t.loop_end_beats.to_bits(),
        t.loop_start_seconds.to_bits(),
        t.loop_end_seconds.to_bits(),
        t.bar_start.to_bits(),
    ] {
        write_u64(out, value as u64)?;
    }
    write_u64(out, t.tempo.to_bits())?;
    write_u64(out, t.tempo_inc.to_bits())?;
    write_u32(out, t.bar_number as u32)?;
    write_u32(
        out,
        (u32::from(t.time_signature_numerator) << 16) | u32::from(t.time_signature_denominator),
    )
}

pub(crate) fn read_transport(input: &mut impl Read) -> std::io::Result<Option<TransportEvent>> {
    let flags = read_u32(input)?;
    if flags == u32::MAX {
        return Ok(None);
    }
    let song_pos_beats = BeatTime::from_bits(read_u64(input)? as i64);
    let song_pos_seconds = SecondsTime::from_bits(read_u64(input)? as i64);
    let loop_start_beats = BeatTime::from_bits(read_u64(input)? as i64);
    let loop_end_beats = BeatTime::from_bits(read_u64(input)? as i64);
    let loop_start_seconds = SecondsTime::from_bits(read_u64(input)? as i64);
    let loop_end_seconds = SecondsTime::from_bits(read_u64(input)? as i64);
    let bar_start = BeatTime::from_bits(read_u64(input)? as i64);
    let tempo = f64::from_bits(read_u64(input)?);
    let tempo_inc = f64::from_bits(read_u64(input)?);
    let bar_number = read_u32(input)? as i32;
    let meter = read_u32(input)?;
    Ok(Some(TransportEvent {
        header: EventHeader::new_core(0, EventFlags::empty()),
        flags: TransportFlags::from_bits_truncate(flags),
        song_pos_beats,
        song_pos_seconds,
        loop_start_beats,
        loop_end_beats,
        loop_start_seconds,
        loop_end_seconds,
        bar_start,
        tempo,
        tempo_inc,
        bar_number,
        time_signature_numerator: (meter >> 16) as u16,
        time_signature_denominator: meter as u16,
    }))
}

pub(crate) fn read_len_prefixed(input: &mut impl Read, max: usize) -> std::io::Result<Vec<u8>> {
    let len = read_u32(input)? as usize;
    if len > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "child-host message too large",
        ));
    }
    read_exact_vec(input, len)
}

fn f32s_to_bytes(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn read_f32s(input: &mut impl Read, frames: usize) -> std::io::Result<Vec<f32>> {
    read_exact_vec(input, frames * 4).map(|bytes| bytes_to_f32s(&bytes))
}

fn bytes_to_f32s(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

pub(crate) fn write_str(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    write_len_prefixed(out, text.as_bytes())
}

/// `text` cut to [`MAX_PARAM_TEXT`] bytes on a character boundary.
pub(crate) fn clip_text(text: &str) -> &str {
    let mut end = text.len().min(MAX_PARAM_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn read_str(input: &mut impl Read) -> std::io::Result<String> {
    read_len_prefixed(input, MAX_STRING_BYTES).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn read_bounded_count(input: &mut impl Read, max: usize) -> std::io::Result<usize> {
    let count = read_u32(input)? as usize;
    if count > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "child-host list too long",
        ));
    }
    Ok(count)
}

/// One parameter as the child reports it in INIT_OK.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildParam {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    pub stepped: bool,
    /// Named values (LV2 scale points), shown instead of the number.
    pub labels: Vec<(f64, String)>,
    /// How to show a value in its unit, printf style as LV2 writes it
    /// (`"%f dB"`), or empty for a bare number.
    pub unit: String,
    /// The plug-in's own text for `value` (VST3), or empty.
    pub text: String,
}

/// What the parent needs to drive a plug-in it never loads itself.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChildDescriptor {
    pub audio_inputs: u8,
    pub audio_outputs: u8,
    pub midi_input: bool,
    /// Channels of the plug-in's sidechain input (0 for none, else 1 or 2).
    pub sidechain_inputs: u8,
    pub params: Vec<ChildParam>,
}

pub(crate) fn write_descriptor(
    out: &mut impl Write,
    descriptor: &ChildDescriptor,
) -> std::io::Result<()> {
    out.write_all(&[
        descriptor.audio_inputs,
        descriptor.audio_outputs,
        u8::from(descriptor.midi_input),
        descriptor.sidechain_inputs,
    ])?;
    let params = &descriptor.params[..descriptor.params.len().min(MAX_CHILD_PARAMS)];
    write_u32(out, params.len() as u32)?;
    for param in params {
        write_u32(out, param.id)?;
        write_str(out, &param.name)?;
        write_str(out, &param.module)?;
        for value in [param.min, param.max, param.default, param.value] {
            write_u64(out, value.to_bits())?;
        }
        out.write_all(&[u8::from(param.stepped)])?;
        let labels = &param.labels[..param.labels.len().min(MAX_PARAM_LABELS)];
        write_u32(out, labels.len() as u32)?;
        for (value, label) in labels {
            write_u64(out, value.to_bits())?;
            write_str(out, label)?;
        }
        write_str(out, clip_text(&param.unit))?;
        write_str(out, clip_text(&param.text))?;
    }
    Ok(())
}

pub(crate) fn read_descriptor(input: &mut impl Read) -> std::io::Result<ChildDescriptor> {
    let mut io = [0_u8; 4];
    input.read_exact(&mut io)?;
    let count = read_bounded_count(input, MAX_CHILD_PARAMS)?;
    let mut params = Vec::with_capacity(count);
    for _ in 0..count {
        let id = read_u32(input)?;
        let name = read_str(input)?;
        let module = read_str(input)?;
        let mut values = [0.0_f64; 4];
        for value in &mut values {
            *value = f64::from_bits(read_u64(input)?);
        }
        let mut stepped = [0_u8; 1];
        input.read_exact(&mut stepped)?;
        let label_count = read_bounded_count(input, MAX_PARAM_LABELS)?;
        let mut labels = Vec::with_capacity(label_count);
        for _ in 0..label_count {
            let value = f64::from_bits(read_u64(input)?);
            labels.push((value, read_str(input)?));
        }
        let unit = read_str(input)?;
        let text = read_str(input)?;
        let [min, max, default, value] = values;
        params.push(ChildParam {
            id,
            name,
            module,
            min,
            max,
            default,
            value,
            stepped: stepped[0] != 0,
            labels,
            unit,
            text,
        });
    }
    Ok(ChildDescriptor {
        audio_inputs: io[0],
        audio_outputs: io[1],
        midi_input: io[2] != 0,
        sidechain_inputs: io[3].min(2),
        params,
    })
}

/// Everything the child needs to load and activate one instance.
pub struct ChildInit {
    pub bundle_path: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub role: ClapPluginRole,
    pub sample_rate: u32,
    pub max_frames: u32,
    pub midi_channel: u8,
    pub state: Option<Vec<u8>>,
}

fn role_to_u8(role: ClapPluginRole) -> u8 {
    match role {
        ClapPluginRole::Instrument => 0,
        ClapPluginRole::Effect(index) => 1 + index.min(126),
    }
}

fn role_from_u8(value: u8) -> Option<ClapPluginRole> {
    match value {
        0 => Some(ClapPluginRole::Instrument),
        1..=127 => Some(ClapPluginRole::Effect(value - 1)),
        _ => None,
    }
}

enum ControlRequest {
    #[cfg(test)]
    Fence(mpsc::SyncSender<()>),
    SaveState(mpsc::Sender<Option<Vec<u8>>>),
    LoadState(Vec<u8>, mpsc::Sender<bool>),
    /// `Some(title)` opens the editor, `None` closes it.
    Editor(Option<String>, mpsc::Sender<bool>),
    /// Asks the child to stop processing, deactivate and exit (teardown).
    Shutdown,
}

struct PendingSave {
    edit: u32,
    response: mpsc::Receiver<Option<Vec<u8>>>,
}

/// The parent end of one child's pipes.
type ChildPipe = PipeHostProcessor<std::process::ChildStdin, std::process::ChildStdout>;

/// Main-thread access to the audio instance. The audio node owns teardown.
#[derive(Clone)]
pub(crate) struct ChildState {
    control_tx: mpsc::Sender<ControlRequest>,
    pending_save: Arc<Mutex<Option<PendingSave>>>,
    worker: std::thread::Thread,
    /// Offline transport: no host thread services control requests, so
    /// the caller does it on the shared pipe.
    sync: Option<Arc<Mutex<ChildPipe>>>,
    crashed: Arc<AtomicBool>,
    last_edit: Arc<AtomicU32>,
    applied_edit: Arc<AtomicU32>,
    /// The child reported it can show the plug-in's own editor.
    has_editor: bool,
    /// Mirrors the child's editor window, from each BLOCK_OUT.
    editor_open: Arc<AtomicBool>,
    /// The child reported a restart request (see [`BLOCK_FLAG_RESTART`]).
    reload: Arc<AtomicBool>,
}

impl ChildState {
    /// Query only the synchronous offline pipe, after all song blocks have completed.
    /// Never do IPC or call a plug-in's tail extension from the live mixer callback.
    pub(crate) fn offline_tail(&self, timeout: Duration) -> Result<Option<u32>, String> {
        let Some(pipe) = self.sync.as_ref().cloned() else {
            return Ok(None);
        };
        let (tx, rx) = mpsc::channel();
        // A plug-in callback can hang. On timeout the export fails, its owner kills
        // the child during teardown, and we never join a stuck pipe reader.
        std::thread::Builder::new()
            .name("plugin-host-tail".into())
            .spawn(move || {
                let result = pipe
                    .lock()
                    .map_err(|_| std::io::Error::other("plug-in host pipe unavailable"))
                    .and_then(|mut pipe| pipe.read_processed_tail());
                let _ = tx.send(result);
            })
            .map_err(|err| err.to_string())?;
        match rx.recv_timeout(timeout) {
            Ok(Ok(frames)) => Ok(Some(frames)),
            result => {
                self.crashed.store(true, Ordering::Release);
                Err(match result {
                    Ok(Err(error)) => format!("could not read processed plug-in tail: {error}"),
                    _ => "plug-in host did not answer the offline tail query in time".to_owned(),
                })
            }
        }
    }

    /// Whether the plug-in asked for a restart since the last call.
    pub(crate) fn take_reload(&self) -> bool {
        self.reload.swap(false, Ordering::AcqRel)
    }

    /// Whether the child can show the plug-in's own editor window.
    pub(crate) fn has_editor(&self) -> bool {
        self.has_editor && self.sync.is_none()
    }

    /// Whether the child's editor window is opening or open.
    pub(crate) fn editor_open(&self) -> bool {
        !self.crashed() && self.editor_open.load(Ordering::Acquire)
    }

    /// Asks the child to open (`Some(title)`) or close (`None`) the
    /// plug-in's editor. The child answers before the window appears, so
    /// this never holds up audio for long.
    pub(crate) fn editor(&self, title: Option<&str>) -> Result<(), String> {
        if !self.has_editor() {
            return Err("this plug-in has no editor window".to_owned());
        }
        if self.crashed() {
            return Err("the isolated plug-in stopped responding".to_owned());
        }
        let (tx, rx) = mpsc::channel();
        if !self.request(ControlRequest::Editor(title.map(str::to_owned), tx)) {
            return Err("the isolated plug-in stopped responding".to_owned());
        }
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Ok(()),
            Ok(false) => Err("the plug-in host could not open the editor".to_owned()),
            Err(_) => Err("the plug-in host did not answer".to_owned()),
        }
    }

    /// Sends `request` to whoever owns the pipe: the ring transport's host
    /// thread, or (offline) this thread through the shared pipe.
    fn request(&self, request: ControlRequest) -> bool {
        if self.control_tx.send(request).is_err() {
            return false;
        }
        match &self.sync {
            Some(pipe) => {
                if let Ok(mut pipe) = pipe.lock() {
                    pipe.idle();
                }
            }
            None => self.worker.unpark(),
        }
        true
    }

    pub(crate) fn crashed(&self) -> bool {
        self.crashed.load(Ordering::Acquire)
    }

    pub(crate) fn edit_pending(&self) -> bool {
        self.last_edit.load(Ordering::Acquire) != self.applied_edit.load(Ordering::Acquire)
    }

    pub(crate) fn save(&self, timeout: Duration) -> Option<Vec<u8>> {
        let requested = self.last_edit.load(Ordering::Acquire);
        if self.crashed() || requested != self.applied_edit.load(Ordering::Acquire) {
            return None;
        }
        // Main thread only. A slow SAVE is not proof of a dead child.
        // Keep one reply across UI polls; never queue more work behind it
        // or pay another timeout while a snapshot is still in flight.
        let mut pending = self.pending_save.try_lock().ok()?;
        if let Some(previous) = pending.as_ref() {
            match previous.response.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.crashed.store(true, Ordering::Release);
                    return None;
                }
                Ok(blob) => {
                    let current = previous.edit == requested;
                    *pending = None;
                    if current {
                        return self.current_snapshot(requested, blob);
                    }
                    // A newer edit superseded the late response. Ask again.
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        if !self.request(ControlRequest::SaveState(tx)) {
            self.crashed.store(true, Ordering::Release);
            return None;
        }
        match rx.recv_timeout(timeout) {
            Ok(blob) => self.current_snapshot(requested, blob),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                *pending = Some(PendingSave {
                    edit: requested,
                    response: rx,
                });
                None
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.crashed.store(true, Ordering::Release);
                None
            }
        }
    }

    fn current_snapshot(&self, edit: u32, blob: Option<Vec<u8>>) -> Option<Vec<u8>> {
        // The audio thread can enqueue another edit during the IPC round trip.
        if !self.crashed() && self.last_edit.load(Ordering::Acquire) == edit {
            blob
        } else {
            None
        }
    }
}

/// How blocks reach the child.
enum Transport {
    /// Live playback: the ring transport, paced by the audio clock. The
    /// audio thread never waits for the child.
    Ring(Box<IsolatedClient>),
    /// Offline work (export, safety probe): each block is a blocking round
    /// trip on the caller's thread, as fast as the child can go. The ring
    /// would miss every deadline faster than real time.
    Sync(Arc<Mutex<ChildPipe>>),
}

/// Parent-side handle to an isolated node's child process.
pub struct IsolatedBackend {
    transport: Transport,
    pub(crate) state: ChildState,
    child: Arc<Mutex<Option<std::process::Child>>>,
    process_failed: Arc<AtomicBool>,
    param_output: Arc<AtomicBool>,
    ring_latency: u32,
    /// The plug-in's own latency, as the child reports it with each block.
    plugin_latency: Arc<AtomicU32>,
}

impl IsolatedBackend {
    pub(crate) fn accepts_param(&self, id: u32, manual: bool) -> bool {
        match &self.transport {
            Transport::Ring(client) => client.accepts_param(id, manual),
            Transport::Sync(_) => true,
        }
    }

    /// The child may still be waiting for a full quantum. Never save an
    /// older value while a user edit is in transit.
    pub(crate) fn begin_edit(&self) -> u32 {
        // One audio-thread writer. Reserve zero for automation and use a
        // sequence instead of a count so a dropped edit can be superseded.
        let next = self
            .state
            .last_edit
            .load(Ordering::Relaxed)
            .wrapping_add(1)
            .max(1);
        self.state.last_edit.store(next, Ordering::Release);
        next
    }

    /// Total PDC latency: plug-in latency plus two transport quanta. The
    /// plug-in's part follows what the child reports with each block, so a
    /// latency change reaches delay compensation at the next callback.
    /// Real-time safe: one atomic load.
    #[must_use]
    pub fn total_latency(&self) -> u32 {
        let plugin = self
            .plugin_latency
            .load(Ordering::Acquire)
            .min(crate::clap_host::MAX_PLUGIN_LATENCY as u32);
        plugin.saturating_add(self.ring_latency)
    }

    /// Latency added by the in-process ring transport alone (two quanta).
    #[must_use]
    pub fn ring_latency(&self) -> u32 {
        self.ring_latency
    }

    #[must_use]
    pub fn crashed(&self) -> bool {
        self.state.crashed()
    }

    /// Whether the child plug-in reported a `start_processing` or `process` error.
    #[must_use]
    pub fn process_failed(&self) -> bool {
        self.process_failed.load(Ordering::Acquire)
    }

    /// Whether the child missed `STALL_AFTER_MISSES` consecutive deadlines (hung).
    #[must_use]
    pub fn stalled(&self) -> bool {
        match &self.transport {
            Transport::Ring(client) => client.stalled(),
            Transport::Sync(_) => false,
        }
    }

    /// Quanta the child host has completed so far. Tests pace feeding
    /// against this: the transport plays each quantum at a fixed
    /// deadline, so an unpaced tight loop outruns the host thread and
    /// misses every deadline regardless of correctness.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn host_blocks(&self) -> u64 {
        match &self.transport {
            Transport::Ring(client) => client.host_blocks(),
            Transport::Sync(_) => u64::MAX,
        }
    }

    pub(crate) fn take_param_output(&self) -> bool {
        self.param_output.swap(false, Ordering::AcqRel)
    }

    /// Delegates one block to the isolation client (audio thread).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
        transport: Option<&TransportEvent>,
    ) -> bool {
        match &mut self.transport {
            Transport::Ring(client) => client.process_with_transport(
                input_l, input_r, sidechain, output_l, output_r, events, transport,
            ),
            Transport::Sync(pipe) => {
                let Ok(mut pipe) = pipe.lock() else {
                    output_l.fill(0.0);
                    output_r.fill(0.0);
                    return false;
                };
                pipe.set_transport(transport.copied());
                let (sc_l, sc_r) = sidechain.unwrap_or((&[], &[]));
                pipe.process_sc(input_l, input_r, sc_l, sc_r, output_l, output_r, events);
                !self.state.crashed()
            }
        }
    }

    /// Hold the live worker at this point in its control queue until the
    /// test receives the signal or drops the receiver (including on panic).
    #[cfg(test)]
    pub(crate) fn control_fence(&self) -> mpsc::Receiver<()> {
        assert!(self.state.sync.is_none(), "requires a live worker");
        let (tx, rx) = mpsc::sync_channel(0);
        assert!(self.state.request(ControlRequest::Fence(tx)));
        rx
    }

    /// Asks the child for its current state blob (bounded wait).
    pub fn save_state(&self, timeout: Duration) -> Option<Vec<u8>> {
        self.state.save(timeout)
    }

    /// Loads a state blob into the child (bounded wait).
    pub fn load_state(&self, blob: &[u8], timeout: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if !self
            .state
            .request(ControlRequest::LoadState(blob.to_vec(), tx))
        {
            return false;
        }
        rx.recv_timeout(timeout).is_ok_and(|ok| ok)
    }

    #[cfg(test)]
    pub(crate) fn simulate_exit(&self) {
        // Leave detection to the bridge, exactly as for a plug-in crash.
        let mut slot = self.child.lock().unwrap();
        let child = slot.as_mut().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// Kills the child process (hang recovery / teardown).
    pub fn kill_child(&self) {
        self.state.crashed.store(true, Ordering::Release);
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// How long teardown waits for a child to deactivate and exit on its own
/// before killing it.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

impl IsolatedBackend {
    /// Lets a healthy child stop processing, deactivate and destroy its
    /// plug-in (which may write settings or licence files on exit), then
    /// kills it if it has not exited within [`SHUTDOWN_GRACE`].
    fn shut_down(&self) {
        if !self.state.crashed() && self.state.request(ControlRequest::Shutdown) {
            let deadline = std::time::Instant::now() + SHUTDOWN_GRACE;
            while std::time::Instant::now() < deadline {
                let exited = self.child.lock().ok().is_some_and(|mut slot| {
                    slot.as_mut()
                        .is_none_or(|child| child.try_wait().ok().flatten().is_some())
                });
                if exited {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.kill_child();
    }
}

impl Drop for IsolatedBackend {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Bridge between the ring transport's host thread and the child pipe.
/// Runs on the host thread; between block request/response pairs it
/// services queued control requests (state save/load).
struct PipeHostProcessor<W: Write + Send + 'static, R: Read + Send + 'static> {
    clock: Option<Arc<BlockClock>>,
    transport: Option<TransportEvent>,
    writer: std::io::BufWriter<W>,
    reader: std::io::BufReader<R>,
    control_rx: mpsc::Receiver<ControlRequest>,
    applied_edit: Arc<AtomicU32>,
    crashed: Arc<AtomicBool>,
    process_failed: Arc<AtomicBool>,
    param_output: Arc<AtomicBool>,
    editor_open: Arc<AtomicBool>,
    plugin_latency: Arc<AtomicU32>,
    reload: Arc<AtomicBool>,
}

impl<W: Write + Send + 'static, R: Read + Send + 'static> PipeHostProcessor<W, R> {
    fn read_processed_tail(&mut self) -> std::io::Result<u32> {
        self.writer.write_all(&[MSG_OFFLINE_TAIL])?;
        self.writer.flush()?;
        let mut tag = [0];
        self.reader.read_exact(&mut tag)?;
        if tag[0] != MSG_TAIL {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unexpected plug-in tail reply",
            ));
        }
        read_u32(&mut self.reader)
    }

    fn service_control(&mut self) {
        while let Ok(request) = self.control_rx.try_recv() {
            match request {
                #[cfg(test)]
                ControlRequest::Fence(signal) => {
                    let _ = signal.send(());
                }
                ControlRequest::SaveState(reply) => {
                    let result = self
                        .writer
                        .write_all(&[MSG_SAVE_STATE])
                        .and_then(|()| self.writer.flush())
                        .and_then(|()| self.read_state_reply());
                    let blob = result.unwrap_or_else(|_| {
                        self.crashed.store(true, Ordering::Release);
                        None
                    });
                    let _ = reply.send(blob);
                }
                ControlRequest::LoadState(blob, reply) => {
                    let ok = self
                        .writer
                        .write_all(&[MSG_LOAD_STATE])
                        .and_then(|()| write_len_prefixed(&mut self.writer, &blob))
                        .and_then(|()| self.writer.flush())
                        .is_ok()
                        && matches!(self.read_state_reply(), Ok(Some(_)));
                    let _ = reply.send(ok);
                }
                ControlRequest::Editor(title, reply) => {
                    let result = (|| -> std::io::Result<bool> {
                        self.writer.write_all(&[MSG_EDITOR])?;
                        match &title {
                            Some(title) => {
                                self.writer.write_all(&[1])?;
                                write_str(&mut self.writer, title)?;
                            }
                            None => self.writer.write_all(&[0])?,
                        }
                        self.writer.flush()?;
                        let mut reply = [0_u8; 2];
                        self.reader.read_exact(&mut reply)?;
                        if reply[0] != MSG_EDITOR_REPLY {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "unexpected child reply",
                            ));
                        }
                        Ok(reply[1] != 0)
                    })();
                    let ok = result.unwrap_or_else(|_| {
                        self.crashed.store(true, Ordering::Release);
                        false
                    });
                    if ok {
                        self.editor_open.store(title.is_some(), Ordering::Release);
                    }
                    let _ = reply.send(ok);
                }
                ControlRequest::Shutdown => {
                    let _ = self
                        .writer
                        .write_all(&[MSG_SHUTDOWN])
                        .and_then(|()| self.writer.flush());
                }
            }
        }
    }

    fn read_state_reply(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut tag = [0_u8; 1];
        self.reader.read_exact(&mut tag)?;
        if tag[0] != MSG_STATE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unexpected child reply",
            ));
        }
        let len = read_u32(&mut self.reader)?;
        if len == u32::MAX {
            return Ok(None);
        }
        if len as usize > MAX_STATE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "state blob too large",
            ));
        }
        Ok(Some(read_exact_vec(&mut self.reader, len as usize)?))
    }
}

impl<W: Write + Send + 'static, R: Read + Send + 'static> HostProcessor
    for PipeHostProcessor<W, R>
{
    fn set_transport(&mut self, transport: Option<TransportEvent>) {
        self.transport = transport;
    }
    fn idle(&mut self) {
        if !self.crashed.load(Ordering::Acquire) {
            self.service_control();
        }
    }
    fn process(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        // Transport quanta are non-empty. No sidechain planes means no route,
        // not a connected source which happens to be silent.
        self.process_sc(input_l, input_r, &[], &[], output_l, output_r, events);
    }

    #[allow(clippy::too_many_arguments)]
    fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain_l: &[f32],
        sidechain_r: &[f32],
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) {
        output_l.fill(0.0);
        output_r.fill(0.0);
        if self.crashed.load(Ordering::Acquire) {
            return;
        }
        if let Some(clock) = &self.clock {
            clock.started.store(clock.now() + 1, Ordering::Release);
        }
        let frames = input_l.len() as u32;
        let send = (|| -> std::io::Result<()> {
            let tag = if sidechain_l.is_empty() {
                MSG_BLOCK_NO_SIDECHAIN
            } else {
                MSG_BLOCK
            };
            self.writer.write_all(&[tag])?;
            write_u64(&mut self.writer, 0)?; // sequence (informational)
            write_u32(&mut self.writer, frames)?;
            write_transport(&mut self.writer, self.transport)?;
            self.writer.write_all(&f32s_to_bytes(input_l))?;
            self.writer.write_all(&f32s_to_bytes(input_r))?;
            self.writer.write_all(&f32s_to_bytes(sidechain_l))?;
            self.writer.write_all(&f32s_to_bytes(sidechain_r))?;
            write_u32(&mut self.writer, events.len() as u32)?;
            for event in events {
                write_isolation_event(&mut self.writer, event)?;
            }
            self.writer.flush()
        })();
        if send.is_err() {
            self.crashed.store(true, Ordering::Release);
            return;
        }
        // Read BLOCK_OUT: tag, seq, out_l, out_r, status flag byte, then
        // the plug-in's latency.
        let read_back = (|| -> std::io::Result<(Vec<f32>, Vec<f32>, u8, u32)> {
            let mut tag = [0_u8; 1];
            self.reader.read_exact(&mut tag)?;
            if tag[0] != MSG_BLOCK_OUT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unexpected child reply",
                ));
            }
            let _seq = read_u64(&mut self.reader)?;
            let bytes = frames as usize * 4;
            let out_l = bytes_to_f32s(&read_exact_vec(&mut self.reader, bytes)?);
            let out_r = bytes_to_f32s(&read_exact_vec(&mut self.reader, bytes)?);
            let mut flag = [0_u8; 1];
            self.reader.read_exact(&mut flag)?;
            let latency = read_u32(&mut self.reader)?;
            Ok((out_l, out_r, flag[0], latency))
        })();
        if let Some(clock) = &self.clock {
            clock.started.store(0, Ordering::Release);
        }
        match read_back {
            Ok((child_l, child_r, flags, latency)) => {
                self.plugin_latency.store(latency, Ordering::Release);
                if let Some(edit) = events.iter().rev().find(|event| {
                    event.kind == crate::plugin_isolation::EVENT_PARAM && event.b != 0
                }) {
                    self.applied_edit.store(edit.b, Ordering::Release);
                }
                output_l.copy_from_slice(&child_l);
                output_r.copy_from_slice(&child_r);
                if flags & BLOCK_FLAG_PARAM_OUTPUT != 0 {
                    self.param_output.store(true, Ordering::Release);
                }
                if flags & BLOCK_FLAG_PROCESS_FAILED != 0 {
                    self.process_failed.store(true, Ordering::Release);
                }
                self.editor_open
                    .store(flags & BLOCK_FLAG_EDITOR_OPEN != 0, Ordering::Release);
                if flags & BLOCK_FLAG_RESTART != 0 {
                    self.reload.store(true, Ordering::Release);
                }
            }
            Err(_) => {
                self.crashed.store(true, Ordering::Release);
            }
        }
        self.idle();
    }
}

fn host_executable_name() -> &'static str {
    if cfg!(windows) {
        "overdaw-plugin-host.exe"
    } else {
        "overdaw-plugin-host"
    }
}

// The final spawn/handshake is still authoritative: do not mistake a
// directory or a stale, non-executable override for an installed host.
fn usable_host(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

fn host_override() -> Option<PathBuf> {
    std::env::var_os("OVERDAW_PLUGIN_HOST_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn resolve_override(path: &Path) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH");
    resolve_override_from(
        path,
        paths.as_ref().into_iter().flat_map(std::env::split_paths),
        cfg!(windows),
    )
}

fn resolve_override_from(
    path: &Path,
    search_paths: impl IntoIterator<Item = PathBuf>,
    windows: bool,
) -> Option<PathBuf> {
    if path.components().count() == 1 && path.is_relative() {
        // Like Command::new, Windows looks for ".exe" on PATH when the
        // command has no extension. Unix uses the name literally.
        let name = if windows && !path.as_os_str().as_encoded_bytes().contains(&b'.') {
            path.with_extension("exe")
        } else {
            path.to_owned()
        };
        return search_paths
            .into_iter()
            .map(|dir| dir.join(&name))
            .find(|candidate| usable_host(candidate));
    }
    // An explicit Windows path may also omit the suffix. Try the
    // suffixed filename first, then the exact path, as Command::new does.
    if windows
        && path.file_name().is_some()
        && !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        let suffixed = path.with_added_extension("exe");
        if usable_host(&suffixed) {
            return Some(suffixed);
        }
    }
    usable_host(path).then(|| path.to_owned())
}

fn resolve_host_executable_from(exe: &Path) -> Option<PathBuf> {
    let name = host_executable_name();
    // Side-by-side in packaged builds (`<dir>/overdaw-plugin-host`), or
    // walking up out of Cargo's test binary layouts (`target/<profile>/deps/`
    // or `target/<profile>/build/<pkg>/<hash>/out/`) to `target/<profile>/`.
    for dir in exe.ancestors().skip(1).take(6) {
        let candidate = dir.join(name);
        if usable_host(&candidate) {
            return Some(candidate);
        }
        if dir.file_name().is_some_and(|segment| segment == "target") {
            break;
        }
    }
    None
}

/// Whether the desktop app can attempt to enable third-party CLAP isolation.
/// Bridge builds host plug-ins through the app itself. Other builds need
/// the standalone helper or a configured override. This does not spawn it.
#[must_use]
pub fn isolation_host_configured() -> bool {
    if let Some(path) = host_override() {
        // The bridge also gives an explicit override priority over self-hosting.
        return resolve_override(&path).is_some();
    }
    cfg!(plugin_bridge) || resolve_host_executable().is_some()
}

/// Locates the `overdaw-plugin-host` executable: `OVERDAW_PLUGIN_HOST_PATH`
/// override, else next to the current executable or in an enclosing Cargo
/// profile directory (`target/<profile>/`).
pub(crate) fn resolve_host_executable() -> Option<PathBuf> {
    if let Some(path) = host_override() {
        return resolve_override(&path);
    }
    let exe = std::env::current_exe().ok()?;
    resolve_host_executable_from(&exe)
}

fn encode_init_message(init: &ChildInit, live: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(
        64 + init.bundle_path.len()
            + init.plugin_id.len()
            + init.plugin_name.len()
            + init.state.as_ref().map_or(0, Vec::len),
    );
    let _ = bytes.write_all(&[MSG_INIT]);
    let _ = write_u32(&mut bytes, CHILD_PROTOCOL_VERSION);
    let _ = write_len_prefixed(&mut bytes, init.bundle_path.as_bytes());
    let _ = write_len_prefixed(&mut bytes, init.plugin_id.as_bytes());
    let _ = write_len_prefixed(&mut bytes, init.plugin_name.as_bytes());
    let _ = bytes.write_all(&[role_to_u8(init.role)]);
    let _ = write_u32(&mut bytes, init.sample_rate);
    let _ = write_u32(&mut bytes, init.max_frames);
    let _ = bytes.write_all(&[init.midi_channel, u8::from(live)]);
    match &init.state {
        Some(blob) => {
            let _ = write_len_prefixed(&mut bytes, blob);
        }
        None => {
            let _ = write_u32(&mut bytes, u32::MAX);
        }
    }
    bytes
}

/// What INIT_OK reports about the loaded instance.
#[derive(Debug)]
struct InitReply {
    latency: u32,
    tail: u32,
    descriptor: ChildDescriptor,
    flags: u8,
}

fn run_init_handshake<W, R>(
    mut writer: W,
    mut reader: R,
    init_bytes: Vec<u8>,
    plugin_id: &str,
    timeout: Duration,
    on_abort: impl FnOnce(),
) -> Result<(InitReply, W, R), String>
where
    W: Write + Send + 'static,
    R: Read + Send + 'static,
{
    let plugin_label = plugin_id.to_owned();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("plugin-host-init".to_owned())
        .spawn(move || {
            let result = (|| -> Result<InitReply, String> {
                writer.write_all(&init_bytes).map_err(|e| e.to_string())?;
                writer.flush().map_err(|e| e.to_string())?;
                let mut tag = [0_u8; 1];
                reader.read_exact(&mut tag).map_err(|e| e.to_string())?;
                if tag[0] == MSG_ERROR {
                    let msg = read_len_prefixed(&mut reader, MAX_STRING_BYTES).unwrap_or_default();
                    return Err(format!(
                        "plug-in host rejected {plugin_label}: {}",
                        String::from_utf8_lossy(&msg)
                    ));
                }
                if tag[0] != MSG_INIT_OK {
                    return Err("unexpected plug-in host handshake reply".into());
                }
                Ok(InitReply {
                    latency: read_u32(&mut reader).map_err(|e| e.to_string())?,
                    tail: read_u32(&mut reader).map_err(|e| e.to_string())?,
                    descriptor: read_descriptor(&mut reader).map_err(|e| e.to_string())?,
                    flags: {
                        let mut flags = [0_u8; 1];
                        reader.read_exact(&mut flags).map_err(|e| e.to_string())?;
                        flags[0]
                    },
                })
            })();
            let _ = tx.send(result.map(|values| (values, writer, reader)));
        })
        .map_err(|err| format!("could not spawn init handshake thread: {err}"))?;

    match rx.recv_timeout(timeout) {
        Ok(Ok((values, writer, reader))) => {
            let _ = handle.join();
            Ok((values, writer, reader))
        }
        Ok(Err(err)) => {
            on_abort();
            let _ = handle.join();
            Err(err)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            on_abort();
            // Return without joining: if a hung plug-in spawned a grandchild
            // inheriting stdout, joining here would re-introduce the UI hang.
            Err(format!("plug-in host timed out initializing {plugin_id}"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            on_abort();
            let _ = handle.join();
            Err("plug-in host init handshake aborted".to_owned())
        }
    }
}

/// How a spawned child receives audio (see [`Transport`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildMode {
    /// Ring transport with this quantum, for the live audio thread.
    Live { quantum: usize },
    /// Blocking round trips, for export and other offline rendering.
    Offline,
}

/// A started child and what it reported at INIT.
pub(crate) struct SpawnedChild {
    pub(crate) backend: IsolatedBackend,
    pub(crate) plugin_latency: u32,
    pub(crate) tail: u32,
    pub(crate) descriptor: ChildDescriptor,
}

/// Spawns the child host for one instance, performs a bounded INIT handshake,
/// and returns the parent-side backend. Blocking (up to `INIT_HANDSHAKE_TIMEOUT`);
/// call from mount/setup code, never audio.
pub fn spawn_isolated_node(init: &ChildInit, quantum: usize) -> Result<IsolatedBackend, String> {
    spawn_child(init, ChildMode::Live { quantum }).map(|child| child.backend)
}

/// Like [`spawn_isolated_node`], also returning the child's descriptor.
pub(crate) fn spawn_child(init: &ChildInit, mode: ChildMode) -> Result<SpawnedChild, String> {
    let exe = resolve_host_executable()
        .ok_or_else(|| "overdaw-plugin-host executable not found".to_owned())?;
    spawn_child_from(&exe, init, mode, INIT_HANDSHAKE_TIMEOUT)
}

fn spawn_child_from(
    exe: &Path,
    init: &ChildInit,
    mode: ChildMode,
    timeout: Duration,
) -> Result<SpawnedChild, String> {
    let mut command = std::process::Command::new(exe);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    // The installed DAW is a GUI app on Windows, so a console child would
    // otherwise open its own console window per isolated plug-in.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("could not spawn plug-in host {}: {err}", exe.display()))?;
    let writer = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "plug-in host stdin unavailable".to_owned())?,
    );
    let reader = std::io::BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| "plug-in host stdout unavailable".to_owned())?,
    );
    let child_slot = Arc::new(Mutex::new(Some(child)));
    let init_bytes = encode_init_message(init, matches!(mode, ChildMode::Live { .. }));
    let kill_child = || {
        if let Ok(mut slot) = child_slot.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    };
    let (reply, writer, reader) = run_init_handshake(
        writer,
        reader,
        init_bytes,
        &init.plugin_id,
        timeout,
        kill_child,
    )?;
    let (control_tx, control_rx) = mpsc::channel();
    let crashed = Arc::new(AtomicBool::new(false));
    let process_failed = Arc::new(AtomicBool::new(false));
    let param_output = Arc::new(AtomicBool::new(false));
    let applied_edit = Arc::new(AtomicU32::new(0));
    let editor_open = Arc::new(AtomicBool::new(false));
    let plugin_latency = Arc::new(AtomicU32::new(reply.latency));
    let reload = Arc::new(AtomicBool::new(false));
    let block_limit = OFFLINE_BLOCK_LIMIT_MS.load(Ordering::Relaxed);
    let processor = PipeHostProcessor {
        clock: (mode == ChildMode::Offline && block_limit > 0)
            .then(|| BlockClock::watch(&child_slot, block_limit))
            .flatten(),
        reload: Arc::clone(&reload),
        editor_open: Arc::clone(&editor_open),
        plugin_latency: Arc::clone(&plugin_latency),
        transport: None,
        applied_edit: Arc::clone(&applied_edit),
        writer,
        reader,
        control_rx,
        crashed: Arc::clone(&crashed),
        process_failed: Arc::clone(&process_failed),
        param_output: Arc::clone(&param_output),
    };
    let (transport, worker, sync, ring_latency) = match mode {
        ChildMode::Live { quantum } => {
            let client = crate::plugin_isolation::spawn_in_process_host(
                processor,
                init.sample_rate,
                quantum,
            )
            .map_err(|err| format!("could not start isolation transport: {err}"))?;
            let worker = client.worker();
            let ring_latency = client.latency_frames();
            (
                Transport::Ring(Box::new(client)),
                worker,
                None,
                ring_latency,
            )
        }
        ChildMode::Offline => {
            let pipe = Arc::new(Mutex::new(processor));
            (
                Transport::Sync(Arc::clone(&pipe)),
                std::thread::current(),
                Some(pipe),
                0,
            )
        }
    };
    Ok(SpawnedChild {
        backend: IsolatedBackend {
            state: ChildState {
                worker,
                sync,
                pending_save: Arc::default(),
                control_tx,
                crashed: Arc::clone(&crashed),
                last_edit: Arc::new(AtomicU32::new(0)),
                applied_edit,
                has_editor: reply.flags & INIT_FLAG_HAS_EDITOR != 0,
                editor_open,
                reload,
            },
            transport,
            child: child_slot,
            process_failed,
            param_output,
            ring_latency,
            plugin_latency,
        },
        plugin_latency: reply.latency,
        tail: reply.tail,
        descriptor: reply.descriptor,
    })
}

/// Applies one transported event to a child-side node. Parameter IDs and
/// values arrive at full `u32`/`f64` precision, and sequenced notes carry
/// the parent's note ID so the child allocates, holds, and releases the
/// same voices (dropping it here made every note-off a live-key release).
fn apply_event(node: &mut ClapAudioNode, event: &IsolationEvent) {
    use crate::plugin_isolation::{
        EVENT_BYPASS, EVENT_CC, EVENT_CHANNEL_PRESSURE, EVENT_CHOKE, EVENT_NOTE_OFF, EVENT_NOTE_ON,
        EVENT_PARAM, EVENT_PARAM_MOD, EVENT_PITCH_BEND, EVENT_POLY_PRESSURE, EVENT_PROGRAM_CHANGE,
        EVENT_RESET,
    };
    match event.kind {
        EVENT_NOTE_ON => node.queue_note_on(
            event.sample_offset,
            event.a.min(127) as u8,
            event.b.min(127) as u8,
            event.channel,
            event.note_id,
        ),
        EVENT_NOTE_OFF => node.queue_note_off(
            event.sample_offset,
            event.a.min(127) as u8,
            event.channel,
            event.note_id,
        ),
        EVENT_PARAM => {
            node.queue_automation_value(event.a, event.value);
        }
        EVENT_PARAM_MOD => {
            node.queue_param_mod(event.a, event.value);
        }
        EVENT_CC => node.queue_control_change(
            event.sample_offset,
            event.a.min(127) as u8,
            event.b.min(127) as u8,
            event.channel,
        ),
        // Pitch bend rides in `a` as its `i32` bit pattern.
        EVENT_PITCH_BEND => node.queue_bend_with_range(
            event.sample_offset,
            (event.a as i32).clamp(-8192, 8191) as i16,
            event.channel,
            event.b.min(96) as u8,
        ),
        EVENT_PROGRAM_CHANGE => {
            node.queue_program_change(event.sample_offset, event.a.min(127) as u8, event.channel)
        }
        EVENT_CHANNEL_PRESSURE => {
            node.queue_channel_pressure(event.sample_offset, event.b.min(127) as u8, event.channel)
        }
        EVENT_POLY_PRESSURE => node.queue_poly_pressure(
            event.sample_offset,
            event.a.min(127) as u8,
            event.b.min(127) as u8,
            event.channel,
        ),
        EVENT_BYPASS => {
            node.set_bypassed(event.a != 0);
            // Notes must not stick across the toggle: offs queued while
            // the parent was bypassed never reached the child.
            node.queue_all_notes_off();
        }
        EVENT_RESET => {
            node.reset();
            node.queue_all_notes_off();
        }
        EVENT_CHOKE => node.queue_all_notes_off(),
        _ => {}
    }
}

/// The descriptor a CLAP child reports, from its loaded instance.
pub(crate) fn clap_descriptor(
    loaded: &mut LoadedClapPlugin,
    node: &ClapAudioNode,
) -> ChildDescriptor {
    let (audio_inputs, audio_outputs, midi_input, sidechain_inputs) = node.child_io();
    ChildDescriptor {
        audio_inputs,
        audio_outputs,
        midi_input,
        sidechain_inputs,
        params: loaded
            .list_params()
            .into_iter()
            .filter(|param| !param.is_readonly)
            .map(|param| ChildParam {
                id: param.id,
                name: param.name,
                module: param.module,
                min: param.min_value,
                max: param.max_value,
                default: param.default_value,
                value: param.value,
                stepped: param.is_stepped,
                labels: Vec::new(),
                unit: String::new(),
                text: param.display,
            })
            .collect(),
    }
}

/// What INIT asks the child to load.
pub(crate) struct LoadSpec {
    pub(crate) bundle: String,
    pub(crate) plugin_id: String,
    pub(crate) plugin_name: String,
    pub(crate) role: ClapPluginRole,
    pub(crate) sample_rate: u32,
    pub(crate) max_frames: usize,
    pub(crate) midi_channel: u8,
    /// Playing in the DAW. An offline render keeps one activation: its
    /// latency must not move under the file being written.
    pub(crate) live: bool,
    pub(crate) state: Option<Vec<u8>>,
}

/// The plug-in's audio half, owned by the protocol thread. A CLAP
/// instance's main half lives on the main thread (`child_main.rs`); an LV2
/// instance stays here whole, as lilv's world cannot change threads.
enum Hosted {
    Clap(ClapHosted),
    #[cfg(lv2_host)]
    Lv2(Box<crate::lv2_host::Lv2Instance>),
    /// The block processor; the instance is on the main thread.
    #[cfg(target_os = "linux")]
    Vst3(Box<crate::vst3_host::Vst3Audio>),
}

/// A CLAP plug-in's audio half, and what a restart has to carry over.
struct ClapHosted {
    /// `None` after a failed restart: the slot passes audio through until
    /// the DAW remounts it.
    node: Option<Box<ClapAudioNode>>,
    midi_channel: u8,
    live: bool,
    bypassed: bool,
}

impl ClapHosted {
    /// Restarts the plug-in in place. Returns whether the DAW must remount
    /// the slot instead.
    fn restart(&mut self, main: &MainLink) -> bool {
        if !self.live {
            return true;
        }
        let Some(mut node) = self.node.take() else {
            return false;
        };
        let ports = node.child_io();
        node.stop_processing();
        let restarted = main
            .call(|reply| MainRequest::RestartClap(node, reply))
            .unwrap_or_else(|| Err("the plug-in host's main thread stopped".to_owned()));
        match restarted {
            Ok(mut node) => {
                if self.midi_channel != 0 {
                    node.set_midi_channel(self.midi_channel);
                }
                if self.bypassed {
                    node.set_bypassed(true);
                }
                let remount = node.child_io() != ports;
                self.node = Some(node);
                remount
            }
            Err(err) => {
                eprintln!("overdaw-plugin-host: restart failed: {err}");
                true
            }
        }
    }
}

impl Hosted {
    fn load(main: &MainLink, spec: LoadSpec) -> Result<(Self, LoadReport), String> {
        #[cfg(target_os = "linux")]
        if crate::clap_host::is_vst3_plugin_id(&spec.plugin_id) {
            let (audio, report) = main
                .call(|reply| MainRequest::LoadVst3(Box::new(spec), reply))
                .ok_or_else(|| "the plug-in host's main thread stopped".to_owned())??;
            return Ok((Self::Vst3(audio), report));
        }
        if crate::clap_host::is_lv2_plugin_id(&spec.plugin_id) {
            #[cfg(lv2_host)]
            {
                let mut instance = crate::lv2_host::Lv2Instance::load(
                    Path::new(&spec.bundle),
                    &spec.plugin_id,
                    spec.role,
                    spec.sample_rate,
                    spec.max_frames,
                    spec.midi_channel,
                    spec.state.as_deref(),
                )?;
                let has_editor = instance.attach_editor(main);
                let report = LoadReport {
                    latency: instance.latency(),
                    tail: 0,
                    descriptor: instance.descriptor(),
                    has_editor,
                };
                return Ok((Self::Lv2(Box::new(instance)), report));
            }
            #[cfg(not(lv2_host))]
            return Err("this overdaw-plugin-host was built without LV2 support".to_owned());
        }
        let (midi_channel, live) = (spec.midi_channel, spec.live);
        let (node, report) = main
            .call(|reply| MainRequest::LoadClap(Box::new(spec), reply))
            .ok_or_else(|| "the plug-in host's main thread stopped".to_owned())??;
        Ok((
            Self::Clap(ClapHosted {
                node: Some(node),
                midi_channel,
                live,
                bypassed: false,
            }),
            report,
        ))
    }

    /// Restarts a CLAP plug-in that asked for it. Returns whether the DAW
    /// must remount the slot instead. (VST3 restarts on its main thread;
    /// LV2 has no such request.)
    fn restart(&mut self, main: &MainLink) -> bool {
        match self {
            Self::Clap(clap) => clap.restart(main),
            #[cfg(any(lv2_host, target_os = "linux"))]
            _ => false,
        }
    }

    /// Runs one block. Returns the BLOCK_OUT status flags.
    #[allow(clippy::too_many_arguments)]
    fn process(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
        transport: Option<&TransportEvent>,
        events: &[IsolationEvent],
    ) -> u8 {
        match self {
            Self::Clap(clap) => {
                for event in events {
                    if event.kind == crate::plugin_isolation::EVENT_BYPASS {
                        clap.bypassed = event.a != 0;
                    }
                }
                let Some(node) = &mut clap.node else {
                    let kept = in_l.len().min(out_l.len()).min(frames);
                    out_l[..kept].copy_from_slice(&in_l[..kept]);
                    out_r[..kept].copy_from_slice(&in_r[..kept]);
                    return 0;
                };
                for event in events {
                    apply_event(node, event);
                }
                node.process_block_sc(in_l, in_r, sidechain, out_l, out_r, frames, transport);
                let param_output = node.take_plugin_param_output();
                let process_failed = node.processing_failed();
                u8::from(param_output) | (u8::from(process_failed) * BLOCK_FLAG_PROCESS_FAILED)
            }
            #[cfg(lv2_host)]
            Self::Lv2(instance) => {
                let _ = transport;
                let ok = instance.process(in_l, in_r, sidechain, out_l, out_r, frames, events);
                let param_output = instance.take_ui_edits();
                u8::from(param_output) | (u8::from(!ok) * BLOCK_FLAG_PROCESS_FAILED)
            }
            #[cfg(target_os = "linux")]
            Self::Vst3(audio) => {
                let ok = audio.process(
                    in_l, in_r, sidechain, out_l, out_r, frames, transport, events,
                );
                u8::from(audio.take_edits()) | (u8::from(!ok) * BLOCK_FLAG_PROCESS_FAILED)
            }
        }
    }

    /// The plug-in's latency now: CLAP's from its last activation (a
    /// change restarts it), LV2's latency port after the last run, VST3's after
    /// its last restart.
    fn latency(&self) -> u32 {
        match self {
            Self::Clap(clap) => clap.node.as_ref().map_or(0, |node| node.plugin_latency()),
            #[cfg(lv2_host)]
            Self::Lv2(instance) => instance.latency(),
            #[cfg(target_os = "linux")]
            Self::Vst3(audio) => audio.latency(),
        }
    }

    fn save_state(&mut self, main: &MainLink) -> Option<Vec<u8>> {
        match self {
            Self::Clap(_) => main.call(MainRequest::SaveState).flatten(),
            #[cfg(target_os = "linux")]
            Self::Vst3(_) => main.call(MainRequest::SaveState).flatten(),
            #[cfg(lv2_host)]
            Self::Lv2(instance) => instance.save_state(),
        }
    }

    fn load_state(&mut self, main: &MainLink, blob: Vec<u8>) -> bool {
        match self {
            Self::Clap(_) => main
                .call(|reply| MainRequest::LoadState(blob, reply))
                .unwrap_or(false),
            #[cfg(target_os = "linux")]
            Self::Vst3(_) => main
                .call(|reply| MainRequest::LoadState(blob, reply))
                .unwrap_or(false),
            #[cfg(lv2_host)]
            Self::Lv2(instance) => instance.load_state(&blob).is_ok(),
        }
    }
}

/// The child's end of the protocol pipe. With LV2 support the protocol
/// moves to a private copy of fd 1 and fd 1 is pointed at stderr: plug-ins
/// (and lilv) that print to stdout must not corrupt the byte stream.
fn protocol_output() -> Box<dyn Write> {
    #[cfg(lv2_host)]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: plain descriptor calls. `dup` returns a fresh descriptor
        // this process owns, which the File takes over. `dup2` only
        // replaces fd 1, whose previous target the duplicate still holds.
        unsafe {
            let private = libc::dup(1);
            if private >= 0 && libc::dup2(2, 1) >= 0 {
                return Box::new(std::fs::File::from_raw_fd(private));
            }
            if private >= 0 {
                libc::close(private);
            }
        }
    }
    Box::new(std::io::stdout().lock())
}

/// Child-process entry point (the `overdaw-plugin-host` binary). Returns
/// the process exit code.
pub fn run_child_host() -> i32 {
    crate::child_main::run(run_protocol)
}

/// The protocol thread: reads requests from the parent and answers each in
/// order. Returns the process exit code.
fn run_protocol(main: MainLink) -> i32 {
    let stdin = std::io::stdin();
    let mut input = std::io::BufReader::new(stdin.lock());
    let mut output = std::io::BufWriter::new(protocol_output());
    let mut hosted: Option<Hosted> = None;
    loop {
        let mut tag = [0_u8; 1];
        match input.read_exact(&mut tag) {
            Ok(()) => {}
            Err(_) => return 0, // parent went away
        }
        match tag[0] {
            MSG_INIT => {
                let protocol_version = read_u32(&mut input).ok();
                let bundle = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_id = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_name = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let (role_raw, sample_rate, max_frames, midi_channel, live, state_len) = (
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_u32(&mut input).ok(),
                    read_u32(&mut input).ok(),
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_exact_vec(&mut input, 1).is_ok_and(|v| v == [1]),
                    read_u32(&mut input).ok(),
                );
                let parsed = (|| -> Result<(), String> {
                    match protocol_version {
                        Some(version) if version == CHILD_PROTOCOL_VERSION => {}
                        Some(version) => {
                            return Err(format!(
                                "plug-in host protocol mismatch: parent speaks \
                                 {version}, helper speaks {CHILD_PROTOCOL_VERSION}; \
                                 rebuild overdaw-plugin-host"
                            ));
                        }
                        None => return Err("plug-in host handshake truncated".to_owned()),
                    }
                    let role = role_raw
                        .and_then(role_from_u8)
                        .ok_or_else(|| "bad role byte".to_owned())?;
                    let state = match state_len {
                        Some(u32::MAX) | None => None,
                        Some(len) if len as usize > MAX_STATE_BYTES => {
                            return Err("initial state too large".to_owned());
                        }
                        Some(len) => Some(
                            read_exact_vec(&mut input, len as usize).map_err(|e| e.to_string())?,
                        ),
                    };
                    let spec = LoadSpec {
                        bundle: bundle.map_err(|e| e.to_string())?,
                        plugin_id: plugin_id.map_err(|e| e.to_string())?,
                        plugin_name: plugin_name.map_err(|e| e.to_string())?,
                        role,
                        sample_rate: sample_rate.unwrap_or(48_000).max(8_000),
                        max_frames: (max_frames.unwrap_or(4096) as usize)
                            .clamp(1, crate::MAX_BLOCK_FRAMES),
                        midi_channel: midi_channel.unwrap_or(0).min(15),
                        live,
                        state,
                    };
                    let (new_hosted, report) = Hosted::load(&main, spec)?;
                    hosted = Some(new_hosted);
                    output
                        .write_all(&[MSG_INIT_OK])
                        .map_err(|e| e.to_string())?;
                    write_u32(&mut output, report.latency).map_err(|e| e.to_string())?;
                    write_u32(&mut output, report.tail).map_err(|e| e.to_string())?;
                    write_descriptor(&mut output, &report.descriptor).map_err(|e| e.to_string())?;
                    let flags = if report.has_editor {
                        INIT_FLAG_HAS_EDITOR
                    } else {
                        0
                    };
                    output.write_all(&[flags]).map_err(|e| e.to_string())?;
                    output.flush().map_err(|e| e.to_string())
                })();
                if let Err(message) = parsed {
                    let _ = output.write_all(&[MSG_ERROR]);
                    let _ = write_len_prefixed(&mut output, message.as_bytes());
                    let _ = output.flush();
                    return 1;
                }
            }
            MSG_BLOCK | MSG_BLOCK_NO_SIDECHAIN => {
                let Some(hosted) = hosted.as_mut() else {
                    return 1;
                };
                let seq = read_u64(&mut input).unwrap_or(0);
                let frames = read_u32(&mut input).unwrap_or(0) as usize;
                if frames > crate::MAX_BLOCK_FRAMES {
                    return 1;
                }
                let Ok(transport) = read_transport(&mut input) else {
                    return 1;
                };
                let in_l = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let in_r = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let sidechain = if tag[0] == MSG_BLOCK {
                    let Ok(left) = read_f32s(&mut input, frames) else {
                        return 0;
                    };
                    let Ok(right) = read_f32s(&mut input, frames) else {
                        return 0;
                    };
                    Some((left, right))
                } else {
                    None
                };
                let count = read_u32(&mut input).unwrap_or(0) as usize;
                let mut events = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    match read_isolation_event(&mut input) {
                        Ok(event) => events.push(event),
                        // Truncated stream: the parent is gone.
                        Err(_) => return 0,
                    }
                }
                let mut out_l = vec![0.0_f32; frames];
                let mut out_r = vec![0.0_f32; frames];
                // Before this block's events, so none is lost with the old
                // activation.
                let remount = main.restart.swap(false, Ordering::AcqRel) && hosted.restart(&main);
                let mut flags = hosted.process(
                    &in_l,
                    &in_r,
                    sidechain
                        .as_ref()
                        .map(|(l, r)| (l.as_slice(), r.as_slice())),
                    &mut out_l,
                    &mut out_r,
                    frames,
                    transport.as_ref(),
                    &events,
                );
                if main.editor.load(Ordering::Acquire) {
                    flags |= BLOCK_FLAG_EDITOR_OPEN;
                }
                if remount {
                    flags |= BLOCK_FLAG_RESTART;
                }
                let latency = hosted.latency();
                let send = (|| -> std::io::Result<()> {
                    output.write_all(&[MSG_BLOCK_OUT])?;
                    write_u64(&mut output, seq)?;
                    output.write_all(&f32s_to_bytes(&out_l))?;
                    output.write_all(&f32s_to_bytes(&out_r))?;
                    output.write_all(&[flags])?;
                    write_u32(&mut output, latency)?;
                    output.flush()
                })();
                if send.is_err() {
                    return 0;
                }
            }
            MSG_OFFLINE_TAIL => {
                let Some(Hosted::Clap(clap)) = hosted.as_mut() else {
                    return 1;
                };
                let Some(node) = &mut clap.node else { return 1 };
                if clap.live {
                    return 1;
                }
                // The protocol thread owns the actual processed CLAP audio handle.
                // No tail extension means zero; no live callback or shadow is queried.
                let tail = node.processed_local_tail().unwrap_or(0);
                if output
                    .write_all(&[MSG_TAIL])
                    .and_then(|()| write_u32(&mut output, tail))
                    .and_then(|()| output.flush())
                    .is_err()
                {
                    return 0;
                }
            }
            MSG_SAVE_STATE => {
                let blob = hosted.as_mut().and_then(|h| h.save_state(&main));
                let failed = output.write_all(&[MSG_STATE]).is_err();
                if failed {
                    return 0;
                }
                match blob {
                    Some(blob) => {
                        let _ = write_len_prefixed(&mut output, &blob);
                    }
                    None => {
                        let _ = write_u32(&mut output, u32::MAX);
                    }
                }
                let _ = output.flush();
            }
            MSG_LOAD_STATE => {
                let blob = match read_len_prefixed(&mut input, MAX_STATE_BYTES) {
                    Ok(blob) => blob,
                    Err(_) => return 0,
                };
                let ok = hosted
                    .as_mut()
                    .is_some_and(|hosted| hosted.load_state(&main, blob));
                let _ = output.write_all(&[MSG_STATE]);
                if ok {
                    let _ = write_u32(&mut output, 0);
                } else {
                    let _ = write_u32(&mut output, u32::MAX);
                }
                let _ = output.flush();
            }
            MSG_EDITOR => {
                let mut op = [0_u8; 1];
                if input.read_exact(&mut op).is_err() {
                    return 0;
                }
                let title = if op[0] == 1 {
                    match read_str(&mut input) {
                        Ok(title) => Some(title),
                        Err(_) => return 0,
                    }
                } else {
                    None
                };
                // Answer at once; the main thread opens the window. The
                // flag reads "open" from now on, so the parent's next
                // block does not mistake a slow window for a closed one.
                let accepted = hosted.is_some();
                if accepted {
                    main.editor.store(title.is_some(), Ordering::Release);
                    main.send(MainRequest::Editor(title));
                }
                let send = output
                    .write_all(&[MSG_EDITOR_REPLY, u8::from(accepted)])
                    .and_then(|()| output.flush());
                if send.is_err() {
                    return 0;
                }
            }
            MSG_SHUTDOWN => {
                // Stop processing here, on the audio thread, before the
                // main thread deactivates and destroys the plug-in.
                if let Some(Hosted::Clap(clap)) = hosted.as_mut()
                    && let Some(node) = &mut clap.node
                {
                    node.stop_processing();
                }
                return 0;
            }
            _ => return 1,
        }
    }
}

/// `overdaw-plugin-host --scan-lv2 <bundle>`: writes one record per LV2
/// plug-in in `bundle` to stdout (see `clap_host::lv2`). Reads metadata
/// only; no plug-in code runs. Returns the process exit code.
pub fn run_lv2_scan(bundle: &Path) -> i32 {
    let mut output = std::io::BufWriter::new(protocol_output());
    #[cfg(lv2_host)]
    {
        let records = crate::lv2_host::scan_bundle(bundle);
        let written =
            crate::clap_host::write_lv2_scan(&mut output, &records).and_then(|()| output.flush());
        i32::from(written.is_err())
    }
    #[cfg(not(lv2_host))]
    {
        let _ = (bundle, &mut output);
        eprintln!("overdaw-plugin-host was built without LV2 support");
        2
    }
}

/// Describes the LV2 plug-ins in `bundle` through `overdaw-plugin-host
/// --scan-lv2`, killing the helper if it takes longer than the scan timeout.
pub(crate) fn scan_lv2_bundle(
    bundle: &Path,
) -> Result<Vec<crate::clap_host::DiscoveredClapPlugin>, String> {
    let exe = resolve_host_executable().ok_or_else(|| {
        "overdaw-plugin-host is missing. Build or install it alongside the DAW".to_owned()
    })?;
    scan_bundle_with(&exe, Scan::Lv2, bundle, SCAN_TIMEOUT)
}

/// `overdaw-plugin-host --scan-vst3 <bundle>`: writes one record per VST3
/// class in `bundle` to stdout (see `clap_host::vst3`). Loads the module,
/// whose code runs here, in the helper. Returns the process exit code.
pub fn run_vst3_scan(bundle: &Path) -> i32 {
    #[cfg(target_os = "linux")]
    {
        let mut output = std::io::BufWriter::new(protocol_output());
        match crate::vst3_host::scan_bundle(bundle) {
            Ok(records) => {
                let written = crate::clap_host::write_vst3_scan(&mut output, &records)
                    .and_then(|()| output.flush());
                i32::from(written.is_err())
            }
            Err(message) => {
                eprintln!("overdaw-plugin-host: {}: {message}", bundle.display());
                1
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = bundle;
        eprintln!("overdaw-plugin-host hosts VST3 through the bridge on this system");
        2
    }
}

/// Describes the VST3 classes in `bundle` through `overdaw-plugin-host
/// --scan-vst3`, killing the helper if it takes longer than the scan timeout.
/// A module that crashes while loading takes only the helper down.
pub(crate) fn scan_vst3_bundle(
    bundle: &Path,
) -> Result<Vec<crate::clap_host::DiscoveredClapPlugin>, String> {
    let exe = resolve_host_executable().ok_or_else(|| {
        "overdaw-plugin-host is missing. Build or install it alongside the DAW".to_owned()
    })?;
    scan_bundle_with(&exe, Scan::Vst3, bundle, SCAN_TIMEOUT)
}

#[derive(Clone, Copy)]
enum Scan {
    Lv2,
    Vst3,
}

impl Scan {
    fn flag(self) -> &'static str {
        match self {
            Self::Lv2 => "--scan-lv2",
            Self::Vst3 => "--scan-vst3",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Lv2 => "LV2",
            Self::Vst3 => "VST3",
        }
    }

    fn parse(
        self,
        bundle: &Path,
        bytes: Vec<u8>,
    ) -> std::io::Result<Vec<crate::clap_host::DiscoveredClapPlugin>> {
        let mut input = std::io::Cursor::new(bytes);
        match self {
            Self::Lv2 => crate::clap_host::parse_lv2_scan(bundle, &mut input),
            Self::Vst3 => crate::clap_host::parse_vst3_scan(bundle, &mut input),
        }
    }
}

fn scan_bundle_with(
    exe: &Path,
    scan: Scan,
    bundle: &Path,
    timeout: Duration,
) -> Result<Vec<crate::clap_host::DiscoveredClapPlugin>, String> {
    let label = scan.label();
    let mut child = std::process::Command::new(exe)
        .arg(scan.flag())
        .arg(bundle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not spawn plug-in host {}: {err}", exe.display()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "plug-in host stdout unavailable".to_owned())?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("plugin-scan".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(result);
        })
        .map_err(|err| format!("could not start the {label} scan reader: {err}"))?;
    let bytes = match rx.recv_timeout(timeout) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{label} scan of {} failed: {err}",
                bundle.display()
            ));
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{label} scan of {} timed out", bundle.display()));
        }
    };
    let status = child.wait().map_err(|err| err.to_string())?;
    if !status.success() {
        return Err(format!(
            "{label} scan of {} failed ({status})",
            bundle.display()
        ));
    }
    scan.parse(bundle, bytes).map_err(|err| {
        format!(
            "{label} scan of {} returned bad data: {err}",
            bundle.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_isolation::{
        EVENT_BYPASS, EVENT_NOTE_ON, EVENT_PARAM, EVENT_PARAM_MOD, EVENT_PITCH_BEND,
    };

    #[test]
    fn event_wire_round_trips_high_bit_param_ids_f64_values_note_ids_and_channels() {
        // The old i32/f32 wire format clamped parameter IDs at i32::MAX
        // and downcast values; both must now survive bit-exactly, along
        // with sequenced note IDs and explicit MIDI channels.
        let events = vec![
            IsolationEvent {
                channel: None,
                sample_offset: 3,
                kind: EVENT_PARAM,
                a: 0x8000_0001,
                b: 0,
                value: 0.123_456_789_012_345_67,
                note_id: None,
            },
            IsolationEvent {
                channel: None,
                sample_offset: 0,
                kind: EVENT_PARAM_MOD,
                a: u32::MAX,
                b: 0,
                value: -1.0 / 3.0,
                note_id: None,
            },
            IsolationEvent {
                channel: Some(5),
                sample_offset: 17,
                kind: EVENT_NOTE_ON,
                a: 60,
                b: 100,
                value: 0.0,
                note_id: Some(0x01FF_FFFF_FFFF_FFFF),
            },
            IsolationEvent {
                channel: Some(15),
                sample_offset: 0,
                kind: EVENT_PITCH_BEND,
                a: (-8192_i32) as u32,
                b: 0,
                value: 0.0,
                note_id: None,
            },
        ];
        let mut buf = Vec::new();
        for event in &events {
            write_isolation_event(&mut buf, event).unwrap();
        }
        let mut cursor = std::io::Cursor::new(buf);
        let decoded: Vec<_> = events
            .iter()
            .map(|_| read_isolation_event(&mut cursor).unwrap())
            .collect();
        assert_eq!(decoded, events);
    }

    #[test]
    fn apply_event_bypass_toggles_the_child_node() {
        let (_loaded, mut node) = LoadedClapPlugin::load_from_path(
            Path::new(crate::clap_host::BUILTIN_BUNDLE_PATH),
            "org.overdaw.chorus",
            "OverDAW Chorus",
            ClapPluginRole::Effect(0),
            48_000,
            256,
            None,
        )
        .unwrap();
        assert!(!node.is_bypassed());
        apply_event(
            &mut node,
            &IsolationEvent {
                kind: EVENT_BYPASS,
                a: 1,
                ..IsolationEvent::default()
            },
        );
        assert!(node.is_bypassed());
        apply_event(
            &mut node,
            &IsolationEvent {
                kind: EVENT_BYPASS,
                a: 0,
                ..IsolationEvent::default()
            },
        );
        assert!(!node.is_bypassed());
    }

    fn write_test_host(path: &Path) {
        std::fs::write(path, b"test helper").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn host_override_rejects_missing_directory_and_unexecutable_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join(host_executable_name());
        let app = dir.path().join("overdaw");
        assert_eq!(resolve_override(&host), None);
        assert_eq!(resolve_override(dir.path()), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&host, b"not executable").unwrap();
            std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(resolve_override(&host), None);
            assert_eq!(resolve_host_executable_from(&app), None);
        }
        write_test_host(&host);
        assert_eq!(resolve_override(&host), Some(host.clone()));
        assert_eq!(resolve_host_executable_from(&app), Some(host));
    }

    #[test]
    fn windows_host_override_resolves_implicit_exe_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let paths = || [dir.path().to_owned()];
        let bare = Path::new("overdaw-plugin-host");
        let path = dir.path().join(bare);
        let exe = path.with_extension("exe");
        write_test_host(&exe);

        assert_eq!(
            resolve_override_from(bare, paths(), true),
            Some(exe.clone())
        );
        assert_eq!(resolve_override_from(&path, [], true), Some(exe.clone()));
        assert_eq!(resolve_override_from(&exe, [], true), Some(exe));
        assert_eq!(resolve_override_from(bare, paths(), false), None);
        assert_eq!(resolve_override_from(&path, [], false), None);

        let versioned = dir.path().join("custom-host.1");
        let versioned_exe = versioned.with_added_extension("exe");
        write_test_host(&versioned_exe);
        assert_eq!(
            resolve_override_from(&versioned, [], true),
            Some(versioned_exe)
        );
        assert_eq!(
            resolve_override_from(Path::new("custom-host.1"), paths(), true),
            None,
            "a bare command with an extension is searched literally"
        );
    }

    #[test]
    fn resolve_host_executable_finds_side_by_side_and_cargo_test_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let name = host_executable_name();
        let target_dir = dir.path().join("target");
        let debug_dir = target_dir.join("debug");
        std::fs::create_dir_all(&debug_dir).unwrap();
        let host_bin = debug_dir.join(name);
        write_test_host(&host_bin);

        let side_by_side = debug_dir.join("overdaw.exe");
        let deps_bin = debug_dir.join("deps").join("daw_engine-abc.exe");
        let build_out_bin = debug_dir
            .join("build")
            .join("daw-engine")
            .join("hash")
            .join("out")
            .join("daw_engine-abc.exe");
        let triple_out_bin = target_dir
            .join("x86_64-unknown-linux-gnu")
            .join("debug")
            .join("build")
            .join("daw-engine")
            .join("hash")
            .join("out")
            .join("daw_engine-abc");
        let triple_host = target_dir
            .join("x86_64-unknown-linux-gnu")
            .join("debug")
            .join(name);
        std::fs::create_dir_all(triple_host.parent().unwrap()).unwrap();
        write_test_host(&triple_host);

        assert_eq!(
            resolve_host_executable_from(&side_by_side),
            Some(host_bin.clone())
        );
        assert_eq!(
            resolve_host_executable_from(&deps_bin),
            Some(host_bin.clone())
        );
        assert_eq!(resolve_host_executable_from(&build_out_bin), Some(host_bin));
        assert_eq!(
            resolve_host_executable_from(&triple_out_bin),
            Some(triple_host)
        );

        // Do not climb above `target/` into unrelated parent folders.
        let decoy = dir.path().join(name);
        write_test_host(&decoy);
        let isolated_root = target_dir.join("release").join("deps").join("daw_engine");
        assert_eq!(resolve_host_executable_from(&isolated_root), None);

        // A debug helper does not satisfy a release install. Building the
        // matching sidecar makes it immediately discoverable.
        let release = target_dir.join("release");
        let app = release.join("daw-ui");
        assert_eq!(resolve_host_executable_from(&app), None);
        std::fs::create_dir_all(&release).unwrap();
        let release_host = release.join(name);
        write_test_host(&release_host);
        assert_eq!(resolve_host_executable_from(&app), Some(release_host));
    }

    #[test]
    fn init_handshake_times_out_and_invokes_abort() {
        let (req_r, req_w) = std::io::pipe().unwrap();
        let (resp_r, resp_w) = std::io::pipe().unwrap();
        let held_req = Arc::new(Mutex::new(Some(req_r)));
        let held_resp = Arc::new(Mutex::new(Some(resp_w)));
        let aborted = Arc::new(AtomicBool::new(false));
        let init = ChildInit {
            bundle_path: "test.clap".to_owned(),
            plugin_id: "org.example.hung".to_owned(),
            plugin_name: "Hung".to_owned(),
            role: ClapPluginRole::Effect(0),
            sample_rate: 48_000,
            max_frames: 256,
            midi_channel: 0,
            state: None,
        };
        let started = std::time::Instant::now();
        let err = run_init_handshake(
            std::io::BufWriter::new(req_w),
            std::io::BufReader::new(resp_r),
            encode_init_message(&init, true),
            &init.plugin_id,
            Duration::from_millis(40),
            || {
                aborted.store(true, Ordering::Release);
                *held_resp.lock().unwrap() = None;
                *held_req.lock().unwrap() = None;
            },
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(aborted.load(Ordering::Acquire));
        assert!(err.contains("timed out"), "unexpected error: {err}");
    }

    #[test]
    fn descriptor_round_trips_units_texts_and_the_sidechain() {
        let descriptor = ChildDescriptor {
            audio_inputs: 2,
            audio_outputs: 2,
            midi_input: true,
            sidechain_inputs: 1,
            params: vec![ChildParam {
                id: 7,
                name: "Cutoff".to_owned(),
                module: String::new(),
                min: 20.0,
                max: 20_000.0,
                default: 1_000.0,
                value: 440.0,
                stepped: false,
                labels: vec![(20.0, "Low".to_owned())],
                unit: "%f Hz".to_owned(),
                text: "x".repeat(200),
            }],
        };
        let mut bytes = Vec::new();
        write_descriptor(&mut bytes, &descriptor).unwrap();
        let read = read_descriptor(&mut bytes.as_slice()).unwrap();
        assert_eq!(read.sidechain_inputs, 1);
        assert_eq!(read.params[0].unit, "%f Hz");
        assert_eq!(
            read.params[0].text.len(),
            MAX_PARAM_TEXT,
            "long text is cut"
        );
        assert_eq!(
            ChildDescriptor {
                params: vec![ChildParam {
                    text: String::new(),
                    ..read.params[0].clone()
                }],
                ..read
            },
            ChildDescriptor {
                params: vec![ChildParam {
                    text: String::new(),
                    ..descriptor.params[0].clone()
                }],
                ..descriptor
            }
        );
        // A helper claiming more than stereo sidechain is held to two.
        let mut wide = bytes.clone();
        wide[3] = 9;
        assert_eq!(
            read_descriptor(&mut wide.as_slice())
                .unwrap()
                .sidechain_inputs,
            2
        );
    }

    #[test]
    fn block_out_flags_propagate_process_failure_param_output_and_latency() {
        let (_req_r, req_w) = std::io::pipe().unwrap();
        let (resp_r, mut resp_w) = std::io::pipe().unwrap();
        let (_control_tx, control_rx) = mpsc::channel();
        let crashed = Arc::new(AtomicBool::new(false));
        let process_failed = Arc::new(AtomicBool::new(false));
        let param_output = Arc::new(AtomicBool::new(false));
        let plugin_latency = Arc::new(AtomicU32::new(7));
        let mut processor = PipeHostProcessor {
            clock: None,
            reload: Arc::new(AtomicBool::new(false)),
            transport: None,
            writer: std::io::BufWriter::new(req_w),
            reader: std::io::BufReader::new(resp_r),
            control_rx,
            applied_edit: Arc::new(AtomicU32::new(0)),
            crashed: Arc::clone(&crashed),
            process_failed: Arc::clone(&process_failed),
            param_output: Arc::clone(&param_output),
            editor_open: Arc::new(AtomicBool::new(false)),
            plugin_latency: Arc::clone(&plugin_latency),
        };
        resp_w.write_all(&[MSG_BLOCK_OUT]).unwrap();
        write_u64(&mut resp_w, 0).unwrap();
        resp_w.write_all(&f32s_to_bytes(&[0.25; 4])).unwrap();
        resp_w.write_all(&f32s_to_bytes(&[-0.25; 4])).unwrap();
        resp_w
            .write_all(&[BLOCK_FLAG_PARAM_OUTPUT | BLOCK_FLAG_PROCESS_FAILED])
            .unwrap();
        write_u32(&mut resp_w, 96).unwrap();
        resp_w.flush().unwrap();

        let (mut out_l, mut out_r) = ([0.0_f32; 4], [0.0_f32; 4]);
        processor.process_sc(
            &[0.0; 4],
            &[0.0; 4],
            &[0.0; 4],
            &[0.0; 4],
            &mut out_l,
            &mut out_r,
            &[],
        );
        assert!(!crashed.load(Ordering::Acquire));
        assert!(process_failed.load(Ordering::Acquire));
        assert!(param_output.load(Ordering::Acquire));
        assert_eq!(
            plugin_latency.load(Ordering::Acquire),
            96,
            "a new plug-in latency arrives with the block"
        );
        assert_eq!(out_l, [0.25; 4]);
        assert_eq!(out_r, [-0.25; 4]);
    }

    #[test]
    fn a_restart_request_from_the_child_asks_the_daw_to_reload_the_slot() {
        let (_req_r, req_w) = std::io::pipe().unwrap();
        let (resp_r, mut resp_w) = std::io::pipe().unwrap();
        let (_control_tx, control_rx) = mpsc::channel();
        let reload = Arc::new(AtomicBool::new(false));
        let mut processor = PipeHostProcessor {
            clock: None,
            reload: Arc::clone(&reload),
            transport: None,
            writer: std::io::BufWriter::new(req_w),
            reader: std::io::BufReader::new(resp_r),
            control_rx,
            applied_edit: Arc::new(AtomicU32::new(0)),
            crashed: Arc::new(AtomicBool::new(false)),
            process_failed: Arc::new(AtomicBool::new(false)),
            param_output: Arc::new(AtomicBool::new(false)),
            editor_open: Arc::new(AtomicBool::new(false)),
            plugin_latency: Arc::new(AtomicU32::new(0)),
        };
        for flags in [0, BLOCK_FLAG_RESTART] {
            resp_w.write_all(&[MSG_BLOCK_OUT]).unwrap();
            write_u64(&mut resp_w, 0).unwrap();
            resp_w.write_all(&f32s_to_bytes(&[0.0; 4])).unwrap();
            resp_w.write_all(&f32s_to_bytes(&[0.0; 4])).unwrap();
            resp_w.write_all(&[flags]).unwrap();
            write_u32(&mut resp_w, 0).unwrap();
            resp_w.flush().unwrap();
            let (mut out_l, mut out_r) = ([0.0_f32; 4], [0.0_f32; 4]);
            processor.process_sc(
                &[0.0; 4],
                &[0.0; 4],
                &[0.0; 4],
                &[0.0; 4],
                &mut out_l,
                &mut out_r,
                &[],
            );
            assert_eq!(reload.load(Ordering::Acquire), flags != 0);
        }
    }

    #[test]
    fn editor_requests_round_trip_and_block_flags_track_the_window() {
        let (req_r, req_w) = std::io::pipe().unwrap();
        let (resp_r, mut resp_w) = std::io::pipe().unwrap();
        let (control_tx, control_rx) = mpsc::channel();
        let editor_open = Arc::new(AtomicBool::new(false));
        let mut processor = PipeHostProcessor {
            clock: None,
            reload: Arc::new(AtomicBool::new(false)),
            transport: None,
            writer: std::io::BufWriter::new(req_w),
            reader: std::io::BufReader::new(resp_r),
            control_rx,
            applied_edit: Arc::new(AtomicU32::new(0)),
            crashed: Arc::new(AtomicBool::new(false)),
            process_failed: Arc::new(AtomicBool::new(false)),
            param_output: Arc::new(AtomicBool::new(false)),
            editor_open: Arc::clone(&editor_open),
            plugin_latency: Arc::new(AtomicU32::new(0)),
        };
        // The child accepts the open request.
        resp_w.write_all(&[MSG_EDITOR_REPLY, 1]).unwrap();
        resp_w.flush().unwrap();
        let (tx, rx) = mpsc::channel();
        control_tx
            .send(ControlRequest::Editor(Some("Lead".to_owned()), tx))
            .unwrap();
        processor.idle();
        assert!(rx.recv().unwrap());
        assert!(editor_open.load(Ordering::Acquire));
        let mut request = std::io::BufReader::new(req_r);
        let mut tag = [0_u8; 2];
        request.read_exact(&mut tag).unwrap();
        assert_eq!(tag, [MSG_EDITOR, 1]);
        assert_eq!(read_str(&mut request).unwrap(), "Lead");

        // A block without the flag means the user closed the window.
        resp_w.write_all(&[MSG_BLOCK_OUT]).unwrap();
        write_u64(&mut resp_w, 0).unwrap();
        resp_w.write_all(&f32s_to_bytes(&[0.0; 2])).unwrap();
        resp_w.write_all(&f32s_to_bytes(&[0.0; 2])).unwrap();
        resp_w.write_all(&[0]).unwrap();
        write_u32(&mut resp_w, 0).unwrap();
        resp_w.flush().unwrap();
        let (mut out_l, mut out_r) = ([0.0_f32; 2], [0.0_f32; 2]);
        processor.process(&[0.0; 2], &[0.0; 2], &mut out_l, &mut out_r, &[]);
        assert!(!editor_open.load(Ordering::Acquire));
    }
}
