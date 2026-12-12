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
//! parent → child: `1` INIT, `2` BLOCK, `3` SAVE_STATE, `4` LOAD_STATE,
//! `5` SHUTDOWN. Child → parent: `101` INIT_OK, `102` BLOCK_OUT,
//! `103` STATE (u32::MAX length = error), `255` ERROR.
//!
//! Known v1 limits (experimental, opt-in): transport/tempo position is
//! not forwarded (child processes with `transport: None`). Isolated
//! instances use host parameter controls because native windows would
//! only edit the shadow. Project snapshots read the child directly.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::clap_host::{ClapAudioNode, ClapPluginRole, LoadedClapPlugin};
use crate::plugin_isolation::{HostProcessor, IsolatedClient, IsolationEvent};

const MSG_INIT: u8 = 1;
const MSG_BLOCK: u8 = 2;
const MSG_SAVE_STATE: u8 = 3;
const MSG_LOAD_STATE: u8 = 4;
const MSG_SHUTDOWN: u8 = 5;
const MSG_INIT_OK: u8 = 101;
const MSG_BLOCK_OUT: u8 = 102;
const MSG_STATE: u8 = 103;
const MSG_ERROR: u8 = 255;
const MAX_STRING_BYTES: usize = 1 << 20;
const MAX_STATE_BYTES: usize = 1 << 26;

fn write_u32(out: &mut impl Write, value: u32) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_u64(out: &mut impl Write, value: u64) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_len_prefixed(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write_u32(out, bytes.len() as u32)?;
    out.write_all(bytes)
}

fn read_exact_vec(input: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0_u8; len];
    input.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_u32(input: &mut impl Read) -> std::io::Result<u32> {
    let mut buf = [0_u8; 4];
    input.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(input: &mut impl Read) -> std::io::Result<u64> {
    let mut buf = [0_u8; 8];
    input.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

/// Serializes one [`IsolationEvent`] for the BLOCK message: offset, kind,
/// `a`, `b` (full `u32`s), the `f64` value, then the note-id presence byte
/// and the `u64` note id when present. Parent and child are the same
/// build, so the format only has to round-trip losslessly — parameter IDs
/// above `i32::MAX`, `f64` precision, and sequenced note IDs included.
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
    Ok(IsolationEvent {
        sample_offset,
        kind,
        a,
        b,
        value,
        note_id,
    })
}

fn read_len_prefixed(input: &mut impl Read, max: usize) -> std::io::Result<Vec<u8>> {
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
    SaveState(mpsc::Sender<Option<Vec<u8>>>),
    LoadState(Vec<u8>, mpsc::Sender<bool>),
}

/// Main-thread access to the audio instance. The audio node owns teardown.
#[derive(Clone)]
pub(crate) struct ChildState {
    control_tx: mpsc::Sender<ControlRequest>,
    worker: std::thread::Thread,
    crashed: Arc<AtomicBool>,
    last_edit: Arc<AtomicU32>,
    applied_edit: Arc<AtomicU32>,
}

impl ChildState {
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
        let (tx, rx) = mpsc::channel();
        self.control_tx.send(ControlRequest::SaveState(tx)).ok()?;
        self.worker.unpark();
        match rx.recv_timeout(timeout) {
            // The audio thread can enqueue another edit during the IPC round trip.
            Ok(state) if !self.crashed() && self.last_edit.load(Ordering::Acquire) == requested => {
                state
            }
            Ok(_) => None,
            Err(_) => {
                // Prevent an unresponsive child from stalling every UI poll.
                self.crashed.store(true, Ordering::Release);
                None
            }
        }
    }
}

/// Parent-side handle to an isolated node's child process.
pub struct IsolatedBackend {
    client: IsolatedClient,
    pub(crate) state: ChildState,
    child: Arc<Mutex<Option<std::process::Child>>>,
    param_output: Arc<AtomicBool>,
    total_latency: u32,
}

impl IsolatedBackend {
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

    /// Total PDC latency: plug-in latency plus two transport quanta.
    #[must_use]
    pub fn total_latency(&self) -> u32 {
        self.total_latency
    }

    #[must_use]
    pub fn crashed(&self) -> bool {
        self.state.crashed()
    }

    /// Quanta the child host has completed so far. Tests pace feeding
    /// against this: the transport plays each quantum at a fixed
    /// deadline, so an unpaced tight loop outruns the host thread and
    /// misses every deadline regardless of correctness.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn host_blocks(&self) -> u64 {
        self.client.host_blocks()
    }

    pub(crate) fn take_param_output(&self) -> bool {
        self.param_output.swap(false, Ordering::AcqRel)
    }

    /// Delegates one block to the isolation client (audio thread).
    pub(crate) fn process_sc(
        &mut self,
        input_l: &[f32],
        input_r: &[f32],
        sidechain: Option<(&[f32], &[f32])>,
        output_l: &mut [f32],
        output_r: &mut [f32],
        events: &[IsolationEvent],
    ) -> bool {
        self.client
            .process_sc(input_l, input_r, sidechain, output_l, output_r, events)
    }

    /// Asks the child for its current state blob (bounded wait).
    pub fn save_state(&self, timeout: Duration) -> Option<Vec<u8>> {
        self.state.save(timeout)
    }

    /// Loads a state blob into the child (bounded wait).
    pub fn load_state(&self, blob: &[u8], timeout: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if self
            .state
            .control_tx
            .send(ControlRequest::LoadState(blob.to_vec(), tx))
            .is_err()
        {
            return false;
        }
        self.state.worker.unpark();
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

impl Drop for IsolatedBackend {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// Bridge between the ring transport's host thread and the child pipe.
/// Runs on the host thread; between block request/response pairs it
/// services queued control requests (state save/load).
struct PipeHostProcessor {
    writer: std::io::BufWriter<std::process::ChildStdin>,
    reader: std::io::BufReader<std::process::ChildStdout>,
    control_rx: mpsc::Receiver<ControlRequest>,
    applied_edit: Arc<AtomicU32>,
    crashed: Arc<AtomicBool>,
    param_output: Arc<AtomicBool>,
}

impl PipeHostProcessor {
    fn service_control(&mut self) {
        while let Ok(request) = self.control_rx.try_recv() {
            match request {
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

impl HostProcessor for PipeHostProcessor {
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
        let silence = vec![0.0_f32; input_l.len()];
        self.process_sc(
            input_l, input_r, &silence, &silence, output_l, output_r, events,
        );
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
        let frames = input_l.len() as u32;
        let send = (|| -> std::io::Result<()> {
            self.writer.write_all(&[MSG_BLOCK])?;
            write_u64(&mut self.writer, 0)?; // sequence (informational)
            write_u32(&mut self.writer, frames)?;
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
        // Read BLOCK_OUT: tag, seq, out_l, out_r, param_output byte.
        let read_back = (|| -> std::io::Result<(Vec<f32>, Vec<f32>, bool)> {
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
            Ok((out_l, out_r, flag[0] != 0))
        })();
        match read_back {
            Ok((child_l, child_r, param_output)) => {
                if let Some(edit) = events.iter().rev().find(|event| {
                    event.kind == crate::plugin_isolation::EVENT_PARAM && event.b != 0
                }) {
                    self.applied_edit.store(edit.b, Ordering::Release);
                }
                output_l.copy_from_slice(&child_l);
                output_r.copy_from_slice(&child_r);
                if param_output {
                    self.param_output.store(true, Ordering::Release);
                }
            }
            Err(_) => {
                self.crashed.store(true, Ordering::Release);
            }
        }
        self.idle();
    }
}

/// Locates the `overdaw-plugin-host` executable: `OVERDAW_PLUGIN_HOST_PATH`
/// override, else next to the current executable (or its parent, for
/// test binaries under `target/<profile>/deps/`).
fn resolve_host_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OVERDAW_PLUGIN_HOST_PATH")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "overdaw-plugin-host.exe"
    } else {
        "overdaw-plugin-host"
    };
    let dir = exe.parent()?;
    // Cargo also runs unit tests from <profile>/build/daw-engine/<hash>/out.
    // Only test binaries should look this far up for a sibling host.
    #[cfg(test)]
    if dir.ends_with("out")
        && let Some(build) = dir.ancestors().nth(3)
        && build.ends_with("build")
    {
        return Some(build.parent()?.join(name)).filter(|path| path.is_file());
    }
    [dir.join(name), dir.parent()?.join(name)]
        .into_iter()
        .find(|candidate| candidate.exists())
}

/// Spawns the child host for one instance, performs the INIT handshake,
/// and returns the parent-side backend. Blocking (load+activate);
/// call from mount/setup code, never audio.
pub fn spawn_isolated_node(init: &ChildInit, quantum: usize) -> Result<IsolatedBackend, String> {
    let exe = resolve_host_executable()
        .ok_or_else(|| "overdaw-plugin-host executable not found".to_owned())?;
    let mut child = std::process::Command::new(&exe)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not spawn plug-in host {}: {err}", exe.display()))?;
    let mut writer = std::io::BufWriter::new(
        child
            .stdin
            .take()
            .ok_or_else(|| "plug-in host stdin unavailable".to_owned())?,
    );
    let mut reader = std::io::BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| "plug-in host stdout unavailable".to_owned())?,
    );
    let child_slot = Arc::new(Mutex::new(Some(child)));
    let kill_on_error = Arc::clone(&child_slot);
    let handshake = (|| -> Result<(u32, u32), String> {
        writer.write_all(&[MSG_INIT]).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.bundle_path.as_bytes()).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.plugin_id.as_bytes()).map_err(|e| e.to_string())?;
        write_len_prefixed(&mut writer, init.plugin_name.as_bytes()).map_err(|e| e.to_string())?;
        writer
            .write_all(&[role_to_u8(init.role)])
            .map_err(|e| e.to_string())?;
        write_u32(&mut writer, init.sample_rate).map_err(|e| e.to_string())?;
        write_u32(&mut writer, init.max_frames).map_err(|e| e.to_string())?;
        writer
            .write_all(&[init.midi_channel])
            .map_err(|e| e.to_string())?;
        match &init.state {
            Some(blob) => write_len_prefixed(&mut writer, blob).map_err(|e| e.to_string())?,
            None => write_u32(&mut writer, u32::MAX).map_err(|e| e.to_string())?,
        }
        writer.flush().map_err(|e| e.to_string())?;
        let (latency, tail) = {
            let mut tag = [0_u8; 1];
            reader.read_exact(&mut tag).map_err(|e| e.to_string())?;
            if tag[0] == MSG_ERROR {
                let msg = read_len_prefixed(&mut reader, MAX_STRING_BYTES).unwrap_or_default();
                return Err(format!(
                    "plug-in host rejected {}: {}",
                    init.plugin_id,
                    String::from_utf8_lossy(&msg)
                ));
            }
            if tag[0] != MSG_INIT_OK {
                return Err("unexpected plug-in host handshake reply".into());
            }
            (
                read_u32(&mut reader).map_err(|e| e.to_string())?,
                read_u32(&mut reader).map_err(|e| e.to_string())?,
            )
        };
        Ok((latency, tail))
    })();
    // NOTE: the handshake read is blocking; a child that hangs during
    // INIT hangs the caller. Mount already gates on the pre-mount
    // probe, and INIT is a load+activate (no audio), matching the
    // probe's own risk profile. Accepted for v1.
    let (plugin_latency, _tail) = match handshake {
        Ok(values) => values,
        Err(err) => {
            if let Ok(mut slot) = kill_on_error.lock()
                && let Some(mut child) = slot.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(err);
        }
    };
    let (control_tx, control_rx) = mpsc::channel();
    let crashed = Arc::new(AtomicBool::new(false));
    let param_output = Arc::new(AtomicBool::new(false));
    let applied_edit = Arc::new(AtomicU32::new(0));
    let processor = PipeHostProcessor {
        applied_edit: Arc::clone(&applied_edit),
        writer,
        reader,
        control_rx,
        crashed: Arc::clone(&crashed),
        param_output: Arc::clone(&param_output),
    };
    let client =
        crate::plugin_isolation::spawn_in_process_host(processor, init.sample_rate, quantum)
            .map_err(|err| format!("could not start isolation transport: {err}"))?;
    let total_latency = plugin_latency.saturating_add(client.latency_frames());
    Ok(IsolatedBackend {
        state: ChildState {
            worker: client.worker(),
            control_tx,
            crashed: Arc::clone(&crashed),
            last_edit: Arc::new(AtomicU32::new(0)),
            applied_edit,
        },
        client,
        child: child_slot,
        param_output,
        total_latency,
    })
}

/// Applies one transported event to a child-side node. Parameter IDs and
/// values arrive at full `u32`/`f64` precision, and sequenced notes carry
/// the parent's note ID so the child allocates, holds, and releases the
/// same voices (dropping it here made every note-off a live-key release).
fn apply_event(node: &mut ClapAudioNode, event: &IsolationEvent) {
    use crate::plugin_isolation::{
        EVENT_BYPASS, EVENT_CC, EVENT_CHOKE, EVENT_NOTE_OFF, EVENT_NOTE_ON, EVENT_PARAM,
        EVENT_PARAM_MOD, EVENT_PITCH_BEND, EVENT_RESET,
    };
    match event.kind {
        EVENT_NOTE_ON => node.queue_note_on(
            event.sample_offset,
            event.a.min(127) as u8,
            event.b.min(127) as u8,
            event.note_id,
        ),
        EVENT_NOTE_OFF => {
            node.queue_note_off(event.sample_offset, event.a.min(127) as u8, event.note_id)
        }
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
        ),
        // Pitch bend rides in `a` as its `i32` bit pattern.
        EVENT_PITCH_BEND => node.queue_pitch_bend(
            event.sample_offset,
            (event.a as i32).clamp(-8192, 8191) as i16,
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

/// Child-process main loop (the `overdaw-plugin-host` binary). Returns
/// the process exit code.
pub fn run_child_host() -> i32 {
    let stdin = std::io::stdin();
    let mut input = std::io::BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut output = std::io::BufWriter::new(stdout.lock());
    let mut loaded: Option<LoadedClapPlugin> = None;
    let mut node: Option<Box<ClapAudioNode>> = None;
    loop {
        let mut tag = [0_u8; 1];
        match input.read_exact(&mut tag) {
            Ok(()) => {}
            Err(_) => return 0, // parent went away
        }
        match tag[0] {
            MSG_INIT => {
                let bundle = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_id = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let plugin_name = read_len_prefixed(&mut input, MAX_STRING_BYTES)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                let (role_raw, sample_rate, max_frames, midi_channel, state_len) = (
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_u32(&mut input).ok(),
                    read_u32(&mut input).ok(),
                    read_exact_vec(&mut input, 1)
                        .ok()
                        .and_then(|v| v.first().copied()),
                    read_u32(&mut input).ok(),
                );
                let parsed = (|| -> Result<(), String> {
                    let (bundle, plugin_id, plugin_name) = (
                        bundle.map_err(|e| e.to_string())?,
                        plugin_id.map_err(|e| e.to_string())?,
                        plugin_name.map_err(|e| e.to_string())?,
                    );
                    let role = role_raw
                        .and_then(role_from_u8)
                        .ok_or_else(|| "bad role byte".to_owned())?;
                    let state = match state_len {
                        Some(u32::MAX) | None => None,
                        Some(len) => Some(
                            read_exact_vec(&mut input, len as usize).map_err(|e| e.to_string())?,
                        ),
                    };
                    let (new_loaded, mut new_node) = LoadedClapPlugin::load_from_path(
                        Path::new(&bundle),
                        &plugin_id,
                        &plugin_name,
                        role,
                        sample_rate.unwrap_or(48_000).max(8_000),
                        max_frames.unwrap_or(4096) as usize,
                        state.as_deref(),
                    )
                    .map_err(|err| err.to_string())?;
                    if let Some(channel) = midi_channel.filter(|c| *c != 0) {
                        new_node.set_midi_channel(channel);
                    }
                    let latency = new_node.latency() as u32;
                    let tail = new_node.tail_frames();
                    loaded = Some(new_loaded);
                    node = Some(new_node);
                    output
                        .write_all(&[MSG_INIT_OK])
                        .map_err(|e| e.to_string())?;
                    write_u32(&mut output, latency).map_err(|e| e.to_string())?;
                    write_u32(&mut output, tail).map_err(|e| e.to_string())?;
                    output.flush().map_err(|e| e.to_string())
                })();
                if let Err(message) = parsed {
                    let _ = output.write_all(&[MSG_ERROR]);
                    let _ = write_len_prefixed(&mut output, message.as_bytes());
                    let _ = output.flush();
                    return 1;
                }
            }
            MSG_BLOCK => {
                let Some(node) = node.as_mut() else {
                    return 1;
                };
                let seq = read_u64(&mut input).unwrap_or(0);
                let frames = read_u32(&mut input).unwrap_or(0) as usize;
                if frames > crate::MAX_BLOCK_FRAMES {
                    return 1;
                }
                let in_l = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let in_r = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let sc_l = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
                };
                let sc_r = match read_f32s(&mut input, frames) {
                    Ok(v) => v,
                    Err(_) => return 0,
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
                for event in &events {
                    apply_event(node, event);
                }
                let mut out_l = vec![0.0_f32; frames];
                let mut out_r = vec![0.0_f32; frames];
                node.process_block_sc(
                    &in_l,
                    &in_r,
                    Some((&sc_l, &sc_r)),
                    &mut out_l,
                    &mut out_r,
                    frames,
                    None,
                );
                let param_output = node.take_plugin_param_output();
                let send = (|| -> std::io::Result<()> {
                    output.write_all(&[MSG_BLOCK_OUT])?;
                    write_u64(&mut output, seq)?;
                    output.write_all(&f32s_to_bytes(&out_l))?;
                    output.write_all(&f32s_to_bytes(&out_r))?;
                    output.write_all(&[u8::from(param_output)])?;
                    output.flush()
                })();
                if send.is_err() {
                    return 0;
                }
            }
            MSG_SAVE_STATE => {
                let blob = loaded.as_mut().and_then(|loaded| loaded.save_state().ok());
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
                let ok = loaded
                    .as_mut()
                    .is_some_and(|loaded| loaded.load_state(&blob).is_ok());
                let _ = output.write_all(&[MSG_STATE]);
                if ok {
                    let _ = write_u32(&mut output, 0);
                } else {
                    let _ = write_u32(&mut output, u32::MAX);
                }
                let _ = output.flush();
            }
            MSG_SHUTDOWN => return 0,
            _ => return 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_isolation::{
        EVENT_BYPASS, EVENT_NOTE_ON, EVENT_PARAM, EVENT_PARAM_MOD, EVENT_PITCH_BEND,
    };

    #[test]
    fn event_wire_round_trips_high_bit_param_ids_f64_values_and_note_ids() {
        // The old i32/f32 wire format clamped parameter IDs at i32::MAX
        // and downcast values; both must now survive bit-exactly, along
        // with sequenced note IDs.
        let events = vec![
            IsolationEvent {
                sample_offset: 3,
                kind: EVENT_PARAM,
                a: 0x8000_0001,
                b: 0,
                value: 0.123_456_789_012_345_67,
                note_id: None,
            },
            IsolationEvent {
                sample_offset: 0,
                kind: EVENT_PARAM_MOD,
                a: u32::MAX,
                b: 0,
                value: -1.0 / 3.0,
                note_id: None,
            },
            IsolationEvent {
                sample_offset: 17,
                kind: EVENT_NOTE_ON,
                a: 60,
                b: 100,
                value: 0.0,
                note_id: Some(0x01FF_FFFF_FFFF_FFFF),
            },
            IsolationEvent {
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
}
