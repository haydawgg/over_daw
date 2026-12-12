//! Recording, count-in, and live input for the desktop app.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use daw_core::{
    Command, LiveMidiEvent, MidiControlKind, MidiControlPoint, MidiNote, MidiTake, Project,
    TaggedMidiEvent, TelemetrySnapshot, TempoMap, monotonic_ns,
};
use daw_engine::clap_host::ClapTrackCommand;
use eframe::egui;

use crate::recording_journal::{
    FinishedJournal, RecordingManifest, TakeJournal, journal_parts_for, manifest_path_for,
    write_manifest,
};
use crate::{DawApp, SelectedClip, app_settings};

/// One recently played MIDI event kept for retrospective capture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetroEvent {
    pub(crate) event: LiveMidiEvent,
    pub(crate) at_ns: u64,
    /// Song tick when played during playback (`None` when stopped).
    pub(crate) song_tick: Option<u64>,
}

/// Rolling 60-second buffer of live MIDI played while not recording, so the
/// last phrase can be captured into a clip after the fact.
#[derive(Debug, Default)]
pub(crate) struct RetrospectiveMidiBuffer {
    events: VecDeque<RetroEvent>,
}

const RETRO_MAX_EVENTS: usize = 4_096;
const RETRO_MAX_AGE_NS: u64 = 60_000_000_000;
const RETRO_PHRASE_GAP_NS: u64 = 4_000_000_000;

impl RetrospectiveMidiBuffer {
    pub(crate) fn push(&mut self, event: LiveMidiEvent, at_ns: u64, song_tick: Option<u64>) {
        while self
            .events
            .front()
            .is_some_and(|front| at_ns.saturating_sub(front.at_ns) > RETRO_MAX_AGE_NS)
        {
            self.events.pop_front();
        }
        self.events.push_back(RetroEvent {
            event,
            at_ns,
            song_tick,
        });
        while self.events.len() > RETRO_MAX_EVENTS {
            self.events.pop_front();
        }
    }

    pub(crate) fn has_notes(&self) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
    }

    /// The most recent continuous phrase: walk back from the newest event
    /// until a gap over 4 s; while playing, keep only the last 8 bars.
    pub(crate) fn phrase(&self, ticks_per_bar: u64) -> Vec<RetroEvent> {
        let Some(last) = self.events.back() else {
            return Vec::new();
        };
        let playing_floor = last
            .song_tick
            .map(|tick| tick.saturating_sub(8 * ticks_per_bar.max(1)));
        let mut phrase: Vec<RetroEvent> = Vec::new();
        let mut prev_ns = last.at_ns;
        for event in self.events.iter().rev() {
            if prev_ns.saturating_sub(event.at_ns) > RETRO_PHRASE_GAP_NS && !phrase.is_empty() {
                break;
            }
            if let (Some(floor), Some(tick)) = (playing_floor, event.song_tick)
                && tick < floor
            {
                break;
            }
            prev_ns = event.at_ns;
            phrase.push(*event);
        }
        phrase.reverse();
        phrase
    }
}

/// Hardware notes from different sources may share a pitch. Local keys
/// (computer and on-screen) have no hardware port or channel.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum MidiSource {
    Local,
    Hardware { port: u8, channel: u8 },
}

enum RecordPhase {
    /// Context playback before a punch-in; captured input is discarded.
    PreRoll {
        punch_in_tick: u64,
        punch_out_tick: Option<u64>,
    },
    /// The engine plays the count-in clicks and starts playback on the exact frame it ends.
    CountIn {
        started_at: f64,
        total_beats: u32,
        /// Playhead while the engine is stopped for the count-in; recording starts here.
        start_tick: u64,
        /// Guards against stale "playing" telemetry from before the count-in was queued.
        seen_stopped: bool,
    },
    Recording {
        start_tick: u64,
        active_notes: HashMap<(MidiSource, u8), (u64, u8)>,
        notes: Vec<MidiNote>,
        control_events: Vec<MidiControlPoint>,
        /// Loop length in ticks when loop recording is armed (0 = off).
        loop_len_ticks: u64,
        /// Completed loop wraps seen via timestamps (cumulative tick base).
        wrap_count: u64,
        last_raw_tick: u64,
        /// Playhead tick at the previous poll (audio wrap detection).
        prev_playhead_tick: u64,
        /// Audio pass start frames within `AudioTake.samples` (loop wraps).
        audio_pass_frames: Vec<usize>,
    },
}

pub(super) struct RecordSession {
    pub(super) track_id: u64,
    phase: RecordPhase,
    /// Set when recording the audio input instead of MIDI.
    audio: Option<AudioTake>,
}

/// Audio captured from the input while recording.
#[derive(Default)]
struct AudioTake {
    /// Interleaved stereo tail not yet accepted by the journal writer.
    /// Under normal journalling this stays bounded (the writer queue);
    /// without a journal it retains the whole take (tests/fallback).
    samples: Vec<f32>,
    /// Running peak of the current incomplete waveform bucket.
    peak_cur: f32,
    /// Frames in the current incomplete waveform bucket.
    peak_fill: usize,
    /// Completed waveform buckets awaiting the live display.
    peaks_done: Vec<f32>,
    /// The first drain after the count-in has been trimmed to the recording start.
    started: bool,
    sample_rate: u32,
    /// The input's dropped-frame count when the take began.
    dropped_at_start: u64,
    /// Dropped-frame count already accounted for by silence padding.
    dropped_seen: u64,
    /// The input stream's backend error count when the take began.
    errors_at_start: u64,
    /// Loop-pass start frames within `samples`, stamped per take so extra
    /// tracks keep the same pass structure as the primary take.
    pass_frames: Vec<usize>,
    /// Crash-safe on-disk mirror of `samples` (Plan 7.1); `None` when the
    /// journal could not be created. Dropping it deletes the file.
    journal: Option<TakeJournal>,
    /// Why the journal is missing or stopped, surfaced to the status
    /// line on the next sync instead of failing silent.
    journal_error: Option<String>,
}

/// Longest gap (in seconds) one drain pads with silence; anything longer
/// means the counter is not a real-time stall and is ignored.
const MAX_DROP_PAD_SECS: u64 = 600;

impl AudioTake {
    /// Total captured frames: journaled prefix + pending tail.
    fn captured_frames(&self) -> u64 {
        let journaled = self
            .journal
            .as_ref()
            .map_or(0, |journal| journal.accepted_samples());
        ((journaled + self.samples.len()) / 2) as u64
    }

    /// Appends interleaved stereo audio, advancing the live waveform
    /// buckets. The journal drains `samples` asynchronously; only the
    /// not-yet-accepted tail is retained here.
    fn append_interleaved(&mut self, fresh: &[f32]) {
        self.samples.extend_from_slice(fresh);
        for pair in fresh.as_chunks::<2>().0 {
            self.peak_cur = self.peak_cur.max(pair[0].abs()).max(pair[1].abs());
            self.peak_fill += 1;
            if self.peak_fill >= RECORDING_PEAK_FRAMES {
                self.peaks_done.push(std::mem::take(&mut self.peak_cur));
                self.peak_fill = 0;
            }
        }
    }

    fn append_first_drain(&mut self, fresh: &[f32], elapsed: u64) {
        let keep = elapsed.min((fresh.len() / 2) as u64) as usize * 2;
        self.append_interleaved(&fresh[fresh.len() - keep..]);
        self.started = elapsed > 0;
    }

    /// Drains completed live-waveform buckets.
    fn take_peaks(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.peaks_done)
    }

    /// Appends silence for frames dropped since the last drain.
    fn pad_dropped(&mut self, dropped: u64) {
        let gap = dropped.saturating_sub(self.dropped_seen);
        self.dropped_seen = self.dropped_seen.max(dropped);
        if gap > 0 && gap <= u64::from(self.sample_rate) * MAX_DROP_PAD_SECS {
            // Chunked: a long stall must not allocate one huge silence run.
            let mut remaining = gap as usize;
            while remaining > 0 {
                let n = remaining.min(48_000);
                self.append_interleaved(&vec![0.0; n * 2]);
                remaining -= n;
            }
        }
    }

    /// Mirrors the pending tail to the take's journal. Returns a
    /// pending journal failure (start or writer) exactly once so the
    /// caller can surface it.
    fn sync_journal(&mut self) -> Option<String> {
        if let Some(error) = self.journal_error.take() {
            return Some(error);
        }
        match &mut self.journal {
            Some(journal) => journal
                .append_pending(&mut self.samples)
                .or_else(|| journal.poll_error()),
            None => None,
        }
    }
}

/// Starts a journal for a take on `track_name`. Returns the journal (or
/// `None`) plus the failure to surface when creation was attempted and
/// failed; unit tests never touch the real data dir.
fn start_journal(track_name: &str, sample_rate: u32) -> (Option<TakeJournal>, Option<String>) {
    if cfg!(test) {
        return (None, None);
    }
    let Some(dir) = crate::recording_journal::journal_dir() else {
        return (
            None,
            Some("recording journal unavailable: no data directory".to_owned()),
        );
    };
    match TakeJournal::start(&dir, track_name, sample_rate) {
        Ok(journal) => (Some(journal), None),
        Err(err) => (None, Some(format!("recording journal: {err}"))),
    }
}

/// Applies one raw input drain to a take at finish time: demuxes by the
/// take's channel map, appending + silence-padding a started take, or
/// keeping only the elapsed tail of a not-yet-started one (mirrors the
/// capture poll's apply step). Used to distribute the residual ring
/// buffer (frames since the last poll) into the primary and every extra
/// take before any of them is finished.
fn apply_drained_raw(
    take: &mut AudioTake,
    raw: &[f32],
    raw_channels: usize,
    map: daw_engine::InputChannelMap,
    dropped: u64,
    elapsed_frames: u64,
) {
    let mut fresh = Vec::new();
    daw_engine::demux_interleaved(raw, raw_channels, map, &mut fresh);
    if take.started {
        take.append_interleaved(&fresh);
        take.pad_dropped(dropped);
    } else {
        take.append_first_drain(&fresh, elapsed_frames);
        take.dropped_seen = dropped;
    }
    // Residual-drain path has no status surface; re-queue any failure
    // so the next live sync surfaces it.
    if let Some(error) = take.sync_journal() {
        take.journal_error = Some(error);
    }
}

/// Where a parked take's audio lives. A take that reached the journal is
/// parked as its finished WAV (the journal is the only copy then, so it is
/// never freed from RAM only to be lost); the in-memory variant remains for
/// tests and for the rare case where the journal could not be started.
pub(super) enum ParkedSamples {
    Memory(Vec<f32>),
    /// On-disk take plus the record offset still to apply when it is read
    /// back (`0.0` when the parked file already has the offset applied).
    File {
        path: std::path::PathBuf,
        offset_ms: f32,
    },
}

impl UnsavedTake {
    /// Removes any parked WAV. Only call after the user chose Discard or the
    /// take was successfully adopted; a normal drop leaves the file for
    /// manual recovery after a crash.
    fn discard(mut self) {
        // Explicit discard (or successful adoption): the transaction
        // manifest goes too. `remove_recovery` alone (orphan/park paths)
        // deliberately keeps it for startup reconciliation.
        let manifest = self
            .recovery
            .as_ref()
            .map(|journal| manifest_path_for(&journal.path));
        self.remove_recovery();
        if let Some(manifest) = manifest {
            let _ = std::fs::remove_file(manifest);
        }
    }

    fn remove_recovery(&mut self) {
        if let ParkedSamples::File { path, .. } = &self.source {
            let _ = std::fs::remove_file(path);
        }
        if let Some(journal) = self.recovery.take() {
            journal.remove();
        }
    }
}

/// Why a take did not become a clip. `Orphan` carries a WAV that was
/// produced but could not be placed; the caller parks it so it is never
/// silently deleted with the in-memory buffer.
enum TakeCommitError {
    Nothing,
    Orphan(std::path::PathBuf),
}

impl ParkedSamples {
    /// Bytes this parked take keeps resident in RAM.
    #[cfg(test)]
    pub(super) fn resident_bytes(&self) -> usize {
        match self {
            Self::Memory(samples) => samples.len() * size_of::<f32>(),
            Self::File { .. } => 0,
        }
    }
}

/// A finished audio take that could not be saved yet. The record session is
/// already gone (transport is unlocked); the take waits here until it is
/// retried, saved to a chosen path, or discarded.
pub(super) struct UnsavedTake {
    track_id: u64,
    start_tick: u64,
    /// Interleaved stereo audio and its location (memory or finished WAV).
    source: ParkedSamples,
    /// Keeps the journal locked whenever the take is still referenced by
    /// this session. May cover only a prefix of an in-memory take.
    recovery: Option<FinishedJournal>,
    sample_rate: u32,
    dropped: u64,
    /// Loop-pass source offsets (seconds) captured before the save failed.
    take_offsets: Vec<f64>,
    loop_span: Option<(u64, u64)>,
}

struct StoppedTake {
    track_id: u64,
    audio: AudioTake,
    pass_frames: Vec<usize>,
    destination: Option<RecordingDestination>,
}

struct RecordingDestination {
    dir: PathBuf,
    name: String,
}

#[derive(Clone)]
struct FinalizeSettings {
    start_tick: u64,
    offset_ms: f32,
    loop_span: Option<(u64, u64)>,
    input_counters: Option<(u64, u64)>,
    /// Project file the take belongs to (for the transaction manifest).
    project_path: Option<PathBuf>,
}

struct PublishedTake {
    path: PathBuf,
    decoded: std::sync::Arc<daw_core::DecodedAudio>,
    frames: usize,
}

struct FinalizedTake {
    take: UnsavedTake,
    media: Option<PublishedTake>,
    warning: Option<String>,
}

struct RecordingFinalization {
    generation: u64,
    finished: mpsc::Receiver<Vec<FinalizedTake>>,
}

/// Loop and tempo captured when a take starts. The take's loop passes and
/// tick positions are measured against them, so they stay fixed until the
/// take ends (see [`DawApp::enforce_timing_lock`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimingLock {
    pub(crate) loop_region: daw_core::LoopRegion,
    pub(crate) bpm: f64,
    pub(crate) tempo_points: Vec<daw_core::TempoPoint>,
    signature: daw_core::TimeSignature,
    signature_points: Vec<daw_core::SignaturePoint>,
}

impl TimingLock {
    fn of(project: &daw_core::Project) -> Self {
        Self {
            loop_region: project.transport.loop_region,
            bpm: project.transport.bpm,
            tempo_points: project.tempo_points.clone(),
            signature: project.transport.time_signature,
            signature_points: project.signature_points.clone(),
        }
    }

    /// The engine command carrying the locked value instead of `cmd`'s, for
    /// loop/tempo commands; every other command passes through unchanged.
    pub(crate) fn pin(&self, cmd: Command) -> Command {
        match cmd {
            Command::SetLoopEnabled(_) => Command::SetLoopEnabled(self.loop_region.enabled),
            Command::SetLoopRange { .. } => Command::SetLoopRange {
                start_tick: self.loop_region.start_tick,
                end_tick: self.loop_region.end_tick,
            },
            Command::SetBpm(_) => Command::SetBpm(self.bpm),
            Command::SwapSignatureMap(_) => Command::SwapSignatureMap(daw_core::SignatureMap::new(
                self.signature,
                &self.signature_points,
            )),
            Command::SwapTempoMap(_) => {
                Command::SwapTempoMap(TempoMap::new(self.bpm, &self.tempo_points))
            }
            other => other,
        }
    }
}

/// Audio input and recording state: the shared input stream, monitoring, the
/// record settings, and the take in progress.
pub(crate) struct RecordingState {
    pub(crate) count_in_bars: u8,
    /// Bars of context played before punch-in (0..=4).
    pub(crate) pre_roll_bars: u8,
    /// `(punch_in_tick, punch_out_tick)` after the count-in.
    pending_punch: Option<(u64, Option<u64>)>,
    /// Tick where an in-progress punch recording stops automatically.
    punch_out_tick: Option<u64>,
    /// Additional armed audio tracks captured alongside the primary take.
    extra_audio: Vec<(u64, AudioTake)>,
    pub(crate) record_audio: bool,
    /// MIDI takes merge into an existing overlapping clip (overdub) instead of a new clip.
    pub(crate) midi_overdub: bool,
    pub(crate) input_device: Option<String>,
    /// Which device channels feed the stereo take.
    pub(crate) input_channel_map: daw_engine::InputChannelMap,
    pub(crate) offset_ms: f32,
    pub(crate) calibrated_path: Option<crate::audio_settings::CalibratedPath>,
    /// The one open audio input, shared by recording, monitoring, and the settings test;
    /// opened while any of them needs it (see `update_live_input`).
    pub(crate) live_input: Option<daw_engine::AudioInput>,
    /// Audio Settings' "Test Input" is on.
    pub(crate) input_testing: bool,
    /// Hear the input through the armed track (not saved: it can feed back on speakers).
    pub(crate) monitor_audio: bool,
    /// Track the engine was last told to monitor on (`u64::MAX` = resend).
    pub(crate) monitor_sent_track: u64,
    /// Smoothed input peak for the status-bar meter.
    pub(crate) input_level: f32,
    pub(crate) available_inputs: Vec<daw_engine::OutputDeviceInfo>,
    /// Input devices were listed once (the list is fetched lazily; it can be slow).
    pub(crate) inputs_listed: bool,
    pub(crate) session: Option<RecordSession>,
    finalization: Option<RecordingFinalization>,
    pub(crate) save_after_finalization: Option<bool>,
    /// Finished takes that failed to save (one per track of a multi-track
    /// recording); parked until retried or discarded. Every failed take
    /// gets its own slot so a disk-full stop never drops sibling tracks.
    pub(crate) unsaved_takes: Vec<UnsavedTake>,
    /// `(device, host, output rate)` of the last failed input open. While the
    /// key still matches, `update_live_input` does not retry every frame;
    /// toggling monitoring/testing or changing device/backend clears it.
    pub(crate) input_failure: Option<(Option<String>, Option<daw_engine::HostId>, Option<u32>)>,
    /// Loop/tempo frozen for the take in progress (`None` without a session).
    pub(crate) timing_lock: Option<TimingLock>,
}

impl RecordingState {
    pub(crate) fn is_finalizing(&self) -> bool {
        self.finalization.is_some()
    }

    /// Starts with the record settings saved in `settings`.
    pub(crate) fn new(settings: &app_settings::AppSettings) -> Self {
        Self {
            count_in_bars: settings.count_in_bars,
            pre_roll_bars: settings.pre_roll_bars,
            pending_punch: None,
            punch_out_tick: None,
            extra_audio: Vec::new(),
            record_audio: settings.record_audio,
            midi_overdub: settings.midi_overdub,
            input_device: settings.input_device.clone(),
            input_channel_map: settings.input_channels,
            offset_ms: settings.record_offset_ms,
            calibrated_path: settings.calibrated_path.clone(),
            live_input: None,
            input_testing: false,
            monitor_audio: false,
            monitor_sent_track: 0,
            input_level: 0.0,
            available_inputs: Vec::new(),
            inputs_listed: false,
            session: None,
            finalization: None,
            save_after_finalization: None,
            unsaved_takes: Vec::new(),
            input_failure: None,
            timing_lock: None,
        }
    }
}

/// Monitoring controls only the live instrument path. A silent armed
/// track must still receive the separate timestamped recording queue.
fn monitors_live_midi(track: &daw_core::Track) -> bool {
    track.armed && track.monitor_input && track.accepts_clips()
}

impl DawApp {
    fn connected_midi_inputs(&self) -> Vec<(u8, String)> {
        // Resolve ports by backend slot, not enabled-list position: after
        // a disconnect/reconnect the backend keeps holes that the enabled
        // lists compact away. Without a live host, enabled order matches
        // fresh-connect slot order, so enumerate it as the fallback.
        self.midi.host.as_ref().map_or_else(
            || {
                self.midi
                    .enabled_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        )
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn sync_armed_track(&mut self) {
        if let Some(ch) = &self.channels {
            let monitored = self
                .project
                .tracks
                .iter()
                .find(|t| monitors_live_midi(t))
                .map_or(0, |t| t.id);
            ch.armed_track_id.store(monitored, Ordering::Relaxed);
        }
        let connected_inputs = self.connected_midi_inputs();
        let connected_outputs: Vec<(u8, String)> = self.midi_output.as_ref().map_or_else(
            || {
                self.enabled_midi_output_ports
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index as u8, name.clone()))
                    .collect()
            },
            |host| host.connected_ports(),
        );
        let routing: Vec<(u64, bool, u8, Option<u8>, Option<u8>, u8)> = self
            .project
            .tracks
            .iter()
            .map(|track| {
                let mask = crate::midi_input::in_port_mask(
                    &connected_inputs,
                    track.midi_input_port.as_deref(),
                );
                let output = crate::midi_input::out_port_index(
                    &connected_outputs,
                    track.midi_output_port.as_deref(),
                );
                (
                    track.id,
                    monitors_live_midi(track),
                    mask,
                    track.midi_input_channel,
                    output,
                    track.midi_output_channel,
                )
            })
            .collect();
        for (track_id, armed, mask, channel, output, output_channel) in routing {
            self.send_command(Command::SetTrackMidiArmed { track_id, armed });
            self.send_command(Command::SetTrackMidiInput {
                track_id,
                port_mask: mask,
                channel,
            });
            self.send_command(Command::SetTrackMidiOutput {
                track_id,
                port_index: output,
                channel: output_channel,
            });
        }
    }

    /// Returns `(track_id, monitor_input)` for live computer/on-screen keyboard input.
    pub(super) fn live_input_target(&self) -> Option<(u64, bool)> {
        if let Some(track) = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed && !t.is_frozen())
        {
            return Some((track.id, track.monitor_input));
        }
        let id = self.active_track_id()?;
        let monitor = self
            .project
            .track(id)
            .filter(|t| !t.is_frozen())?
            .monitor_input;
        Some((id, monitor))
    }

    pub(super) fn is_recording(&self) -> bool {
        matches!(
            self.recording.session.as_ref().map(|s| &s.phase),
            Some(RecordPhase::Recording { .. })
        )
    }

    pub(super) fn is_recording_audio(&self) -> bool {
        self.recording
            .session
            .as_ref()
            .is_some_and(|session| session.audio.is_some())
    }

    pub(super) fn count_in_beats_left(&self, ui_time: f64) -> Option<u32> {
        let RecordPhase::CountIn {
            started_at,
            total_beats,
            start_tick,
            ..
        } = &self.recording.session.as_ref()?.phase
        else {
            return None;
        };
        // Prefer the engine's count (it plays the clicks); fall back to the UI clock until
        // the engine has picked up the count-in command.
        let engine_left = self
            .latest_telemetry
            .map_or(0, |telemetry| telemetry.count_in_beats_left);
        let remaining = if engine_left > 0 {
            engine_left
        } else {
            let beat_secs = self
                .project
                .signature_map()
                .at(*start_tick)
                .ticks_per_beat() as f64
                / f64::from(daw_core::PPQ)
                * 60.0
                / self.project.tempo_map().bpm_at_tick(*start_tick);
            let elapsed = ((ui_time - *started_at).max(0.0) / beat_secs).floor() as u32;
            total_beats.saturating_sub(elapsed).max(1)
        };
        Some(remaining)
    }

    /// 1.0 right on each count-in beat, fading to 0 before the next one.
    pub(super) fn count_in_flash(&self, ui_time: f64) -> f32 {
        let Some(RecordPhase::CountIn {
            started_at,
            start_tick,
            ..
        }) = self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        else {
            return 0.0;
        };
        let beat_secs = self
            .project
            .signature_map()
            .at(*start_tick)
            .ticks_per_beat() as f64
            / f64::from(daw_core::PPQ)
            * 60.0
            / self.project.tempo_map().bpm_at_tick(*start_tick);
        let phase = ((ui_time - started_at).max(0.0) / beat_secs).fract() as f32;
        (1.0 - phase).powi(3)
    }

    /// Song tick that was audible at `at_ns` on the [`monotonic_ns`] clock.
    ///
    /// Extrapolates from the engine's last published playhead and steps back one audio
    /// block, since the published position is the block being rendered, not the one heard.
    fn tick_at_ns(&self, at_ns: u64) -> u64 {
        self.latest_telemetry
            .and_then(|t| heard_tick(&t, at_ns, &self.project.tempo_map()))
            .unwrap_or(self.transport.playhead_tick)
    }

    /// Commits or cancels any recording before the engine is replaced, so a count-in
    /// can't wait forever on an engine that no longer exists.
    pub(super) fn end_recording_for_engine_restart(&mut self) {
        let ui_time = self.last_ui_time;
        match self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        {
            Some(RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. }) => {
                self.recording.session = None;
                self.set_status(
                    "Recording cancelled: the audio output changed",
                    true,
                    ui_time,
                );
            }
            Some(RecordPhase::Recording { .. }) => {
                self.finish_recording_as_edit(ui_time);
            }
            None => {}
        }
    }

    pub(super) fn recording_preview(&self) -> Option<(u64, u64, u64)> {
        let session = self.recording.session.as_ref()?;
        let RecordPhase::Recording { start_tick, .. } = session.phase else {
            return None;
        };
        Some((
            session.track_id,
            start_tick,
            self.transport.playhead_tick.max(start_tick),
        ))
    }

    /// Cumulative tick relative to the recording start: loop wraps observed
    /// by per-frame polling advance the base by the loop length so each pass
    /// keeps increasing ticks (pass N = `[N*loop_len, (N+1)*loop_len)`).
    pub(super) fn record_rel_tick(&mut self, at_ns: u64) -> u64 {
        let raw = self.tick_at_ns(at_ns);
        let Some(session) = &mut self.recording.session else {
            return 0;
        };
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            ..
        } = &mut session.phase
        else {
            return 0;
        };
        // Wrap counting lives in `poll_loop_wraps` (per-frame playhead
        // polling); event timestamps only sample the current pass here.
        *last_raw_tick = raw;
        (raw + *wrap_count * *loop_len_ticks).saturating_sub(*start_tick)
    }

    /// Counts loop wraps from the playhead every frame while recording, so
    /// silent passes between MIDI events are not undercounted. Audio loop
    /// passes are stamped at the same moment.
    fn poll_loop_wraps(&mut self) {
        let playhead = self.transport.playhead_tick;
        let Some(session) = &mut self.recording.session else {
            return;
        };
        let RecordSession {
            phase,
            audio,
            track_id: _,
        } = session;
        let RecordPhase::Recording {
            start_tick,
            loop_len_ticks,
            wrap_count,
            last_raw_tick,
            prev_playhead_tick,
            audio_pass_frames,
            ..
        } = phase
        else {
            return;
        };
        if *loop_len_ticks > 0
            && playhead < *last_raw_tick
            && *last_raw_tick - playhead >= (*loop_len_ticks / 8).max(1)
        {
            *wrap_count += 1;
            if let Some(primary) = audio {
                // A poll observes a wrap *after* draining input. The drain
                // may already include part of the next pass. Stamp the
                // actual loop edge, using the locked tempo and input rate.
                let region = self.project.transport.loop_region;
                let tempo = self.project.tempo_map();
                let boundary = |take: &AudioTake| {
                    if region.enabled
                        && region.is_valid()
                        && region.start_tick == *start_tick
                        && region.length_ticks() == *loop_len_ticks
                    {
                        let begin = tempo.tick_to_sample(region.start_tick, take.sample_rate);
                        let end = tempo.tick_to_sample(region.end_tick, take.sample_rate);
                        let frames = end.saturating_sub(begin).saturating_mul(*wrap_count);
                        usize::try_from(frames).unwrap_or(usize::MAX)
                    } else {
                        take.captured_frames() as usize
                    }
                };
                audio_pass_frames.push(boundary(primary));
                for (_, extra) in &mut self.recording.extra_audio {
                    extra.pass_frames.push(boundary(extra));
                }
            }
        }
        *last_raw_tick = playhead;
        *prev_playhead_tick = playhead;
    }

    /// Song tick for retrospective events played right now (playing only).
    fn retro_song_tick(&self) -> Option<u64> {
        self.project
            .transport
            .playing
            .then_some(self.transport.playhead_tick)
    }

    pub(super) fn record_note_on(&mut self, pitch: u8, velocity: u8, at_ns: u64) {
        self.record_local_event(LiveMidiEvent::NoteOn { pitch, velocity }, at_ns);
    }

    pub(super) fn record_note_off(&mut self, pitch: u8, at_ns: u64) {
        self.record_local_event(LiveMidiEvent::NoteOff { pitch }, at_ns);
    }

    fn record_local_event(&mut self, event: LiveMidiEvent, at_ns: u64) {
        if self.recording.session.is_none() {
            self.retro.push(event, at_ns, self.retro_song_tick());
            return;
        }
        let rel = self.record_rel_tick(at_ns);
        self.record_midi_event(MidiSource::Local, event, rel);
    }

    fn record_midi_event(&mut self, source: MidiSource, event: LiveMidiEvent, rel: u64) {
        let Some(RecordSession {
            audio: None,
            phase:
                RecordPhase::Recording {
                    start_tick,
                    active_notes,
                    notes,
                    control_events,
                    ..
                },
            ..
        }) = self.recording.session.as_mut()
        else {
            return;
        };
        if self
            .recording
            .punch_out_tick
            .is_some_and(|end| rel >= end.saturating_sub(*start_tick))
        {
            return;
        }
        let mut finish_note = |pitch, (start, velocity): (u64, u8)| {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: start,
                duration_ticks: rel.saturating_sub(start).max(60),
            });
        };
        let mut control = |kind: MidiControlKind, value| {
            if kind.is_persistable() {
                control_events.push(MidiControlPoint {
                    id: 0,
                    tick: rel,
                    kind,
                    value: kind.clamp_value(value),
                });
            }
        };
        match event {
            LiveMidiEvent::NoteOn { pitch, velocity } => {
                if let Some(previous) = active_notes.insert((source, pitch), (rel, velocity)) {
                    finish_note(pitch, previous);
                }
            }
            LiveMidiEvent::NoteOff { pitch } => {
                if let Some(previous) = active_notes.remove(&(source, pitch)) {
                    finish_note(pitch, previous);
                }
            }
            LiveMidiEvent::AllNotesOff => {
                active_notes.retain(|&(owner, pitch), &mut previous| {
                    if owner == source {
                        finish_note(pitch, previous);
                    }
                    owner != source
                });
            }
            LiveMidiEvent::ControlChange { cc, value } => {
                control(MidiControlKind::ControlChange(cc), i16::from(value))
            }
            LiveMidiEvent::PitchBend(value) => control(MidiControlKind::PitchBend, value),
        }
    }

    pub(super) fn start_recording(&mut self, ui_time: f64) {
        if self.recording.is_finalizing() {
            self.set_status("Finalizing recording…", false, ui_time);
            return;
        }
        // A parked take must be retried/saved/discarded first: recording over
        // it would silently overwrite it when the new take fails to land.
        if !self.recording.unsaved_takes.is_empty() {
            self.set_status("Save or discard the unsaved take first", true, ui_time);
            return;
        }
        if self.recording.session.is_some() {
            self.set_status("Finish the current recording first", true, ui_time);
            return;
        }
        if self.channels.is_none() {
            return;
        }
        let target_track = match recording_target(&self.project, self.active_track_id()) {
            Ok(id) => id,
            Err(message) => {
                self.set_status(message, true, ui_time);
                return;
            }
        };
        if let Some(track) = self.project.track_mut(target_track)
            && !track.armed
        {
            track.armed = true;
        }
        let track_id = target_track;
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_return)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status(
                "Return tracks can't record: select or arm an instrument track",
                true,
                ui_time,
            );
            return;
        }
        if self
            .project
            .track(track_id)
            .is_some_and(daw_core::Track::is_frozen)
        {
            if let Some(track) = self.project.track_mut(track_id) {
                track.armed = false;
            }
            self.set_status("Unfreeze the track before recording", true, ui_time);
            return;
        }
        let audio = if self.recording.record_audio {
            if !self.open_live_input(ui_time) {
                return;
            }
            let Some(input) = self.recording.live_input.as_mut() else {
                return;
            };
            if let Some(track) = self.project.track(track_id) {
                let map = match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                };
                input.set_channel_map(map);
            }
            input.discard();
            let sample_rate = input.sample_rate;
            let track_name = self
                .project
                .track(track_id)
                .map_or("Take", |track| track.name.as_str());
            let (journal, journal_error) = start_journal(track_name, sample_rate);
            Some(AudioTake {
                samples: Vec::new(),
                started: false,
                sample_rate,
                dropped_at_start: input.dropped_frames(),
                dropped_seen: input.dropped_frames(),
                errors_at_start: input.error_count(),
                pass_frames: Vec::new(),
                journal,
                journal_error,
                ..Default::default()
            })
        } else {
            None
        };
        self.recording.extra_audio.clear();
        if let Some(input) = &self.recording.live_input {
            let sample_rate = input.sample_rate;
            let dropped_at_start = input.dropped_frames();
            let errors_at_start = input.error_count();
            self.recording.extra_audio = self
                .project
                .tracks
                .iter()
                .filter(|track| {
                    track.id != track_id
                        && track.armed
                        && track.accepts_clips()
                        && track.input_source != daw_core::TrackInputSource::Midi
                })
                .map(|track| {
                    let (journal, journal_error) = start_journal(&track.name, sample_rate);
                    (
                        track.id,
                        AudioTake {
                            samples: Vec::new(),
                            started: false,
                            sample_rate,
                            dropped_at_start,
                            dropped_seen: dropped_at_start,
                            errors_at_start,
                            pass_frames: Vec::new(),
                            journal,
                            journal_error,
                            ..Default::default()
                        },
                    )
                })
                .collect();
        }
        let source = if audio.is_some() { "audio" } else { "MIDI" };
        self.sync_armed_track();
        // Loop stays enabled in the engine so loop recordings capture one
        // take per pass (finish_recording re-syncs the flag either way).
        let loop_len_ticks = {
            let region = self.project.transport.loop_region;
            if region.enabled && region.is_valid() {
                region.length_ticks()
            } else {
                0
            }
        };

        let meter = self.project.signature_map();
        let punch = self.project.transport.punch_region;
        let punch_in_tick = if punch.punch_in {
            punch.start_tick
        } else {
            self.transport.playhead_tick
        };
        let punch_out_tick =
            (punch.punch_out && punch.end_tick > punch_in_tick).then_some(punch.end_tick);
        let pre_roll_start =
            meter.shift_bars(punch_in_tick, -i64::from(self.recording.pre_roll_bars));
        let needs_pre_roll = punch.punch_in
            && (pre_roll_start < punch_in_tick || self.transport.playhead_tick < punch_in_tick);
        self.recording.punch_out_tick = punch_out_tick;
        self.recording.pending_punch = Some((punch_in_tick, punch_out_tick));
        let sig = meter.at(if needs_pre_roll {
            pre_roll_start
        } else {
            self.transport.playhead_tick
        });
        let total_beats = u32::from(self.recording.count_in_bars) * u32::from(sig.numerator.max(1));
        if total_beats > 0 {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            if needs_pre_roll {
                self.transport
                    .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            }
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, false, cmd_tx);
            self.send_command(Command::StartCountIn { beats: total_beats });
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::CountIn {
                    started_at: ui_time,
                    total_beats,
                    start_tick: if needs_pre_roll {
                        pre_roll_start
                    } else {
                        self.transport.playhead_tick
                    },
                    seen_stopped: false,
                },
            });
            self.set_status(
                format!("Count-in ({} bar)…", self.recording.count_in_bars),
                false,
                ui_time,
            );
        } else if needs_pre_roll {
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .issue_seek_tick(pre_roll_start, &mut self.project.transport, cmd_tx);
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                },
            });
            self.set_status("Pre-roll…", false, ui_time);
        } else {
            let start_tick = self.transport.playhead_tick;
            let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
            self.transport
                .set_playing(&mut self.project.transport, true, cmd_tx);
            self.recording.timing_lock = Some(TimingLock::of(&self.project));
            self.recording.session = Some(RecordSession {
                track_id,
                audio,
                phase: RecordPhase::Recording {
                    start_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: start_tick,
                    prev_playhead_tick: start_tick,
                    audio_pass_frames: Vec::new(),
                },
            });
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
    }

    pub(super) fn finish_recording(&mut self, ui_time: f64, commit: bool) -> bool {
        let cum_rel_end = self.record_rel_tick(monotonic_ns());
        let reached_punch_out = self.reached_punch_out();
        let Some(session) = self.recording.session.take() else {
            return false;
        };
        let punch_out = self.recording.punch_out_tick.take();
        self.recording.pending_punch = None;
        let cmd_tx = self.channels.as_mut().map(|c| &mut c.cmd_tx);
        self.transport
            .set_playing(&mut self.project.transport, false, cmd_tx);
        self.send_command(Command::SetLoopEnabled(
            self.project.transport.loop_region.enabled,
        ));
        let RecordSession {
            track_id,
            phase,
            audio,
        } = session;
        let RecordPhase::Recording {
            start_tick,
            active_notes,
            mut notes,
            mut control_events,
            loop_len_ticks,
            audio_pass_frames,
            ..
        } = phase
        else {
            self.recording.timing_lock = None;
            self.send_command(Command::CancelCountIn);
            self.set_status("Cancelled count-in", false, ui_time);
            return false;
        };
        if !commit {
            self.recording.timing_lock = None;
            self.recording.extra_audio.clear();
            self.set_status("Recording cancelled", false, ui_time);
            return false;
        }
        if let Some(mut take) = audio {
            let mut extras = std::mem::take(&mut self.recording.extra_audio);
            // Drain the residual ring (captured since the last poll) once,
            // demuxing it into the primary and every extra take by their
            // own channel maps, so extra tracks keep the final tail.
            let input_counters =
                self.drain_finish_residual(&mut take, &mut extras, track_id, start_tick);
            let stopped = std::iter::once((track_id, take, audio_pass_frames))
                .chain(extras.into_iter().map(|(track, mut take)| {
                    let frames = std::mem::take(&mut take.pass_frames);
                    (track, take, frames)
                }))
                .map(|(track_id, audio, pass_frames)| StoppedTake {
                    track_id,
                    audio,
                    pass_frames,
                    destination: self.recording_destination(track_id),
                })
                .collect();
            let region = self.project.transport.loop_region;
            let settings = FinalizeSettings {
                start_tick,
                offset_ms: self.recording.offset_ms,
                loop_span: (loop_len_ticks > 0
                    && region.enabled
                    && region.is_valid()
                    && region.start_tick == start_tick
                    && region.length_ticks() == loop_len_ticks)
                    .then_some((region.start_tick, loop_len_ticks)),
                input_counters,
                project_path: self.current_project_path.clone(),
            };
            self.start_recording_finalization(stopped, settings, ui_time);
            if !self.recording.is_finalizing() {
                // The worker could not start and the take was parked; no
                // later completion will release a timing lock.
                self.recording.timing_lock = None;
            }
            // Audio lands asynchronously with its own undo entry.
            return false;
        }
        self.recording.timing_lock = None;
        self.recording.extra_audio.clear();

        let punch_limit = punch_out.map(|end| end.saturating_sub(start_tick));
        let rel_end = match punch_limit {
            Some(limit) if reached_punch_out => limit,
            Some(limit) => cum_rel_end.min(limit),
            None => cum_rel_end,
        };
        for ((_, pitch), (note_start, velocity)) in active_notes {
            notes.push(MidiNote {
                id: 0,
                pitch,
                velocity: velocity.clamp(1, 127),
                start_tick: note_start,
                duration_ticks: rel_end.saturating_sub(note_start).max(60),
            });
        }
        // The usual minimum note length must not extend a last-moment
        // attack past punch-out (or manufacture a new, empty loop pass).
        if let Some(limit) = punch_limit {
            notes.retain_mut(|note| {
                note.duration_ticks = note
                    .duration_ticks
                    .min(limit.saturating_sub(note.start_tick));
                note.duration_ticks > 0
            });
            control_events.retain(|point| point.tick < limit);
        }
        if notes.is_empty() && control_events.is_empty() {
            self.set_status("Recording stopped (no MIDI notes captured)", false, ui_time);
            return false;
        }

        // Loop recording: partition cumulative ticks into passes and keep
        // each as a take on a clip spanning exactly the loop region.
        let region = self.project.transport.loop_region;
        if loop_len_ticks > 0
            && region.enabled
            && region.is_valid()
            && region.start_tick == start_tick
            && region.length_ticks() == loop_len_ticks
        {
            let loop_len = loop_len_ticks;
            let max_cum_end = notes.iter().map(|n| n.end_tick()).max().unwrap_or(0).max(
                control_events
                    .iter()
                    .map(|p| p.tick.saturating_add(1))
                    .max()
                    .unwrap_or(0),
            );
            // The active take is the last pass with content; stopping just
            // after a wrap must not select the new empty pass.
            let pass_count = (max_cum_end.div_ceil(loop_len)).max(1) as usize;
            let active_pass = pass_count - 1;
            let note_total = notes.len();
            let Some(clip_id) =
                self.project
                    .add_clip(track_id, "Recorded MIDI", region.start_tick, loop_len)
            else {
                self.set_status(
                    "Recording target can no longer accept clips — the take could not be placed",
                    true,
                    ui_time,
                );
                return false;
            };
            let mut takes = Vec::new();
            for pass in 0..pass_count {
                let base = pass as u64 * loop_len;
                let mut take_notes = Vec::new();
                for note in &notes {
                    if note.start_tick < base || note.start_tick >= base + loop_len {
                        continue;
                    }
                    let local_start = note.start_tick - base;
                    let local_end =
                        (note.end_tick().min(base + loop_len) - base).max(local_start + 1);
                    let id = if pass == active_pass {
                        match self.project.add_note(
                            track_id,
                            clip_id,
                            note.pitch,
                            note.velocity,
                            local_start,
                            local_end - local_start,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_notes.push(MidiNote {
                        id,
                        pitch: note.pitch,
                        velocity: note.velocity,
                        start_tick: local_start,
                        duration_ticks: local_end - local_start,
                    });
                }
                let mut take_controls = Vec::new();
                for point in &control_events {
                    if point.tick < base || point.tick >= base + loop_len {
                        continue;
                    }
                    let local = point.tick - base;
                    let id = if pass == active_pass {
                        match self.project.add_control_point(
                            track_id,
                            clip_id,
                            point.kind,
                            local,
                            point.value,
                        ) {
                            Some(id) => id,
                            None => continue,
                        }
                    } else {
                        self.project.allocate_id()
                    };
                    take_controls.push(MidiControlPoint {
                        id,
                        tick: local,
                        kind: point.kind,
                        value: point.value,
                    });
                }
                takes.push(MidiTake {
                    name: format!("Take {}", pass + 1),
                    notes: take_notes,
                    control_events: take_controls,
                });
            }
            if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
                clip.takes = takes;
                clip.active_take = active_pass;
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_total} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }

        let meter = self.project.signature_map();
        let clip_start = meter.floor(start_tick, daw_core::GridDivision::Bar);
        let offset = start_tick - clip_start;
        let mut max_note_end = rel_end.saturating_add(offset);
        for note in &mut notes {
            note.start_tick = note.start_tick.saturating_add(offset);
            max_note_end = max_note_end.max(note.end_tick());
        }
        for point in &mut control_events {
            point.tick = point.tick.saturating_add(offset);
            max_note_end = max_note_end.max(point.tick.saturating_add(1));
        }
        let last_tick = clip_start.saturating_add(max_note_end.saturating_sub(1));
        let clip_len = meter
            .next(last_tick, daw_core::GridDivision::Bar)
            .saturating_sub(clip_start);
        let note_count = notes.len();
        // Overdub: merge into the existing clip overlapping the take window
        // (committed at take end) instead of creating an overlapping duplicate.
        if self.recording.midi_overdub {
            let take_end = clip_start.saturating_add(clip_len);
            // The bar-rounded take may overlap a clip that starts after
            // some of the performance. Keep the whole take in a new clip
            // when merging would lose a leading note or controller.
            let first_event = notes
                .iter()
                .map(|n| n.start_tick)
                .chain(control_events.iter().map(|p| p.tick))
                .min()
                .unwrap_or(0);
            let first_tick = clip_start.saturating_add(first_event);
            let existing = self.project.track(track_id).and_then(|track| {
                track
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.start_tick <= first_tick
                            && clip.start_tick < take_end
                            && clip.start_tick.saturating_add(clip.length_ticks) > clip_start
                    })
                    .min_by_key(|clip| clip.start_tick)
                    .map(|clip| {
                        (
                            clip.id,
                            clip.start_tick,
                            clip.start_tick.saturating_add(clip.length_ticks),
                        )
                    })
            });
            if let Some((existing_id, existing_start, existing_end)) = existing {
                let local = |tick: u64| clip_start.saturating_add(tick) - existing_start;
                for note in &notes {
                    self.project.add_note(
                        track_id,
                        existing_id,
                        note.pitch,
                        note.velocity,
                        local(note.start_tick),
                        note.duration_ticks,
                    );
                }
                for point in &control_events {
                    self.project.add_control_point(
                        track_id,
                        existing_id,
                        point.kind,
                        local(point.tick),
                        point.value,
                    );
                }
                let needed_end = existing_end.max(take_end);
                if needed_end > existing_end {
                    let _ = self.project.resize_clip(
                        track_id,
                        existing_id,
                        needed_end - existing_start,
                    );
                }
                if let Some(clip) = self.project.clip_mut(track_id, existing_id) {
                    clip.notes.sort_by_key(|n| (n.start_tick, n.pitch));
                }
                self.selected_track_id = Some(track_id);
                self.selected_clip = Some(SelectedClip::Midi(existing_id));
                self.sync_sequence_to_engine();
                self.set_status(
                    format!("Overdubbed {note_count} MIDI note(s) into clip"),
                    false,
                    ui_time,
                );
                return true;
            }
        }
        if let Some(clip_id) =
            self.project
                .add_clip(track_id, "Recorded MIDI", clip_start, clip_len)
        {
            for note in notes {
                let _ = self.project.add_note(
                    track_id,
                    clip_id,
                    note.pitch,
                    note.velocity,
                    note.start_tick,
                    note.duration_ticks,
                );
            }
            for point in control_events {
                let _ = self.project.add_control_point(
                    track_id,
                    clip_id,
                    point.kind,
                    point.tick,
                    point.value,
                );
            }
            self.selected_track_id = Some(track_id);
            self.selected_clip = Some(SelectedClip::Midi(clip_id));
            self.sync_sequence_to_engine();
            self.set_status(
                format!("Recorded {note_count} MIDI note(s) into clip"),
                false,
                ui_time,
            );
            return true;
        }
        self.set_status(
            "Recording target can no longer accept clips — the take could not be placed",
            true,
            ui_time,
        );
        false
    }

    /// Opens the shared audio input if it isn't open, and hands its monitor feed to the
    /// engine when the input and output run at the same rate. `false` (with a status
    /// message) when the device can't be opened.
    fn open_live_input(&mut self, ui_time: f64) -> bool {
        if self.recording.live_input.is_some() {
            return true;
        }
        let host_id = self
            .audio_host
            .as_ref()
            .map(|host| host.host_id)
            .or(self.selected_host_id);
        match daw_engine::AudioInput::start(
            host_id,
            self.recording.input_device.as_deref(),
            self.recording.input_channel_map,
        ) {
            Ok(mut input) => {
                self.check_calibrated_path(Some(&input));
                let output_rate = self.audio_host.as_ref().map(|host| host.sample_rate);
                if let Some(mut feed) = input.take_monitor_feed()
                    && let Some(output_rate) = output_rate
                {
                    // The feed resamples, so the input may run at a different rate.
                    feed.set_output_rate(output_rate);
                    if let Some(ch) = &mut self.channels {
                        ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitor {
                            feed: Some(Box::new(feed)),
                        });
                    }
                }
                self.recording.monitor_sent_track = u64::MAX;
                self.recording.live_input = Some(input);
                self.recording.input_failure = None;
                true
            }
            Err(err) => {
                // Remember what failed so `update_live_input` does not hammer
                // the device (and the status bar) every frame; the cache key
                // clears itself when device, backend, or rate changes.
                self.recording.input_failure = Some((
                    self.recording.input_device.clone(),
                    self.selected_host_id,
                    self.audio_host.as_ref().map(|host| host.sample_rate),
                ));
                self.set_status(format!("Can't open the audio input: {err}"), true, ui_time);
                false
            }
        }
    }

    /// Stops the shared input and detaches its monitor feed from the engine.
    pub(crate) fn close_live_input(&mut self) {
        if self.recording.live_input.take().is_some()
            && let Some(ch) = &mut self.channels
        {
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitor { feed: None });
            ch.clap_cmd_tx
                .send(ClapTrackCommand::SetMonitorTrack { track_id: 0 });
        }
        self.recording.monitor_sent_track = 0;
    }

    /// Opens the input while recording audio, monitoring, or testing needs it, closes it
    /// otherwise, and keeps the engine monitoring the armed track.
    fn update_live_input(&mut self, ui_time: f64) {
        let recording_audio = self.is_recording_audio();
        let monitor_track = if self.recording.record_audio
            && self.recording.monitor_audio
            && self.audio_host.is_some()
        {
            self.project
                .tracks
                .iter()
                .find(|t| t.armed && t.accepts_clips())
                .map_or(0, |t| t.id)
        } else {
            0
        };
        if !(self.recording.input_testing || recording_audio || monitor_track != 0) {
            self.close_live_input();
            return;
        }
        // The same device/host/rate already failed to open: don't retry (and
        // re-report) every frame. Re-toggling monitoring/testing, changing
        // the input device, or switching backend clears the cached failure.
        let failure_key = (
            self.recording.input_device.clone(),
            self.selected_host_id,
            self.audio_host.as_ref().map(|host| host.sample_rate),
        );
        if self.recording.input_failure.as_ref() == Some(&failure_key) {
            return;
        }
        if !self.open_live_input(ui_time) {
            // Don't retry every frame; the user can turn these back on.
            self.recording.input_testing = false;
            self.recording.monitor_audio = false;
            return;
        }
        if monitor_track != self.recording.monitor_sent_track
            && let Some(ch) = &mut self.channels
        {
            ch.clap_cmd_tx.send(ClapTrackCommand::SetMonitorTrack {
                track_id: monitor_track,
            });
            self.recording.monitor_sent_track = monitor_track;
        }
    }

    /// Moves captured input into the take (dropped during a count-in or when not
    /// recording). The first drain after recording starts keeps only the audio since the
    /// start tick.
    fn capture_audio_input(&mut self) {
        let now_ns = monotonic_ns();
        let tempo = self.project.tempo_map();
        let clock = self.latest_telemetry.as_ref().filter(|t| t.playing);
        let primary_map = self
            .recording
            .session
            .as_ref()
            .map(|session| self.input_map_for_track(session.track_id))
            .unwrap_or_default();
        let extra_maps: Vec<(usize, daw_engine::InputChannelMap)> = self
            .recording
            .extra_audio
            .iter()
            .enumerate()
            .map(|(index, (track_id, _))| (index, self.input_map_for_track(*track_id)))
            .collect();
        let RecordingState {
            live_input,
            session,
            extra_audio,
            input_level,
            ..
        } = &mut self.recording;
        let Some(input) = live_input else {
            *input_level = 0.0;
            self.timeline.recording_peaks.clear();
            return;
        };
        *input_level = input.take_peak().max(*input_level * 0.85);
        let Some(RecordSession {
            audio: Some(take),
            phase,
            ..
        }) = session
        else {
            input.discard();
            self.timeline.recording_peaks.clear();
            return;
        };
        let mut journal_errors: Vec<String> = Vec::new();
        match phase {
            RecordPhase::CountIn { .. } | RecordPhase::PreRoll { .. } => input.discard(),
            RecordPhase::Recording { start_tick, .. } => {
                let Some(clock) = clock else {
                    input.discard();
                    return;
                };
                let start_tick = *start_tick;
                let dropped = input.dropped_frames();
                let mut raw = Vec::new();
                let raw_channels = input.drain_raw_into(&mut raw);
                let mut apply = |take: &mut AudioTake, map: daw_engine::InputChannelMap| {
                    let mut fresh = Vec::new();
                    daw_engine::demux_interleaved(&raw, raw_channels, map, &mut fresh);
                    if take.started {
                        take.append_interleaved(&fresh);
                        // Silence-pad frames dropped since the last drain so
                        // the take stays timeline-aligned (drained audio
                        // first, gap after it).
                        take.pad_dropped(dropped);
                    } else {
                        let elapsed = capture_elapsed_frames(
                            clock,
                            now_ns,
                            &tempo,
                            start_tick,
                            take.sample_rate,
                        );
                        take.append_first_drain(&fresh, elapsed);
                        // Drops before the trimmed start are irrelevant.
                        take.dropped_seen = dropped;
                    }
                    // Every take mirrors every drain; each failure is
                    // reported (once) rather than only the first.
                    journal_errors.extend(take.sync_journal());
                };
                apply(take, primary_map);
                for (index, map) in &extra_maps {
                    if let Some((_, extra)) = extra_audio.get_mut(*index) {
                        apply(extra, *map);
                    }
                }
            }
        }
        // Live waveform buckets completed by this drain (computed
        // incrementally in `append_interleaved`).
        let done_peaks = take.take_peaks();
        self.timeline.recording_peaks.extend(done_peaks);
        self.timeline.recording_sample_rate = take.sample_rate;
        for error in journal_errors {
            self.set_status(
                format!("{error} — this take is no longer crash-protected"),
                true,
                self.last_ui_time,
            );
        }
    }

    /// Moves take journals left by a crashed session to `Recovered Takes`
    /// and says where they went (runs once at startup).
    pub(super) fn recover_journaled_takes(&mut self) {
        let (Some(journal), Some(recovered)) = (
            crate::recording_journal::journal_dir(),
            crate::recording_journal::recovered_dir(),
        ) else {
            return;
        };
        // A published take the latest recovery snapshot already references
        // must stay where the restored project expects it (the snapshot
        // is discovered before this runs); only unreferenced takes move.
        let persisted: Vec<std::path::PathBuf> = self
            .files
            .recovery
            .as_ref()
            .map_or_else(Vec::new, |recovery| recovery.previous_media_paths());
        let moved = crate::recording_journal::recover_orphans_with_persisted(
            &journal, &recovered, &persisted,
        );
        if !moved.is_empty() {
            self.set_status(
                format!(
                    "Recovered {} unsaved recording take(s) from a crash to {}",
                    moved.len(),
                    recovered.display()
                ),
                true,
                0.0,
            );
        }
    }

    fn input_map_for_track(&self, track_id: u64) -> daw_engine::InputChannelMap {
        self.project
            .track(track_id)
            .map_or(self.recording.input_channel_map, |track| {
                match track.input_source {
                    daw_core::TrackInputSource::AudioMono(channel) => {
                        daw_engine::InputChannelMap::Mono(channel)
                    }
                    daw_core::TrackInputSource::AudioStereo(channel) => {
                        daw_engine::InputChannelMap::StereoPair(channel)
                    }
                    daw_core::TrackInputSource::Midi => self.recording.input_channel_map,
                }
            })
    }

    /// Drains the residual input ring buffer (frames arrived since the
    /// last capture poll) exactly once, demuxing it into the primary take
    /// and every extra take by their own channel maps. Runs before any
    /// take is finished, and returns the input's dropped/error counters
    /// at drain time. The finalization worker must not drain the live ring
    /// again, because the still-running stream keeps capturing post-stop
    /// audio while earlier takes are written, and a second drain would
    /// demux that tail through the single live channel map (the
    /// primary's) instead of each take's own.
    fn drain_finish_residual(
        &mut self,
        primary: &mut AudioTake,
        extras: &mut [(u64, AudioTake)],
        primary_track_id: u64,
        start_tick: u64,
    ) -> Option<(u64, u64)> {
        let primary_map = self.input_map_for_track(primary_track_id);
        let extra_maps: Vec<(usize, daw_engine::InputChannelMap)> = extras
            .iter()
            .enumerate()
            .map(|(index, (track_id, _))| (index, self.input_map_for_track(*track_id)))
            .collect();
        // Stop can precede the first UI drain. Use the same sample clock
        // as normal capture, even for a take shorter than a screen refresh.
        let now_ns = monotonic_ns();
        let tempo = self.project.tempo_map();
        let elapsed_frames = |sample_rate: u32| {
            if let Some(clock) = self.latest_telemetry.as_ref().filter(|t| t.playing) {
                capture_elapsed_frames(clock, now_ns, &tempo, start_tick, sample_rate)
            } else {
                tempo
                    .tick_to_sample(self.transport.playhead_tick, sample_rate)
                    .saturating_sub(tempo.tick_to_sample(start_tick, sample_rate))
            }
        };
        let Some(input) = &mut self.recording.live_input else {
            return None;
        };
        let dropped = input.dropped_frames();
        let errors = input.error_count();
        let mut raw = Vec::new();
        let raw_channels = input.drain_raw_into(&mut raw);
        let primary_elapsed = elapsed_frames(primary.sample_rate);
        apply_drained_raw(
            primary,
            &raw,
            raw_channels,
            primary_map,
            dropped,
            primary_elapsed,
        );
        for (index, map) in extra_maps {
            let extra = &mut extras[index].1;
            let elapsed = elapsed_frames(extra.sample_rate);
            apply_drained_raw(extra, &raw, raw_channels, map, dropped, elapsed);
        }
        Some((dropped, errors))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_recording_finalization(
        &mut self,
        stopped: Vec<StoppedTake>,
        settings: FinalizeSettings,
        ui_time: f64,
    ) {
        let (start, batches) = mpsc::sync_channel::<Vec<StoppedTake>>(1);
        let (complete, finished) = mpsc::channel();
        let worker_settings = settings.clone();
        let worker = std::thread::Builder::new()
            .name("recording-finalization".to_owned())
            .spawn(move || {
                if let Ok(stopped) = batches.recv() {
                    let results = stopped
                        .into_iter()
                        .filter_map(|take| finalize_take(take, &worker_settings, true))
                        .collect();
                    let _ = complete.send(results);
                }
            });
        if let Err(err) = worker {
            // Leave the in-memory take and its queued recovery audio intact.
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                format!("Could not start recording finalization: {err}"),
                true,
                ui_time,
            );
            return;
        }
        // The worker's first action is to receive this batch. Capacity one
        // lets the UI hand it off whether the worker has been scheduled or not.
        if let Err(err) = start.try_send(stopped) {
            // A worker that exited before receiving (or an impossible full
            // queue) must not turn into a panic on the UI thread. Keep the
            // take sources intact and let the user retry from the banner.
            let stopped = match err {
                mpsc::TrySendError::Full(stopped) | mpsc::TrySendError::Disconnected(stopped) => {
                    stopped
                }
            };
            for take in stopped {
                if let Some(result) = finalize_take(take, &settings, false) {
                    self.recording.unsaved_takes.push(result.take);
                }
            }
            self.set_status(
                "Recording finalization stopped unexpectedly; the take was parked",
                true,
                ui_time,
            );
            return;
        }
        self.recording.finalization = Some(RecordingFinalization {
            generation: self.project_generation,
            finished,
        });
        self.set_status("Finalizing recording...", false, ui_time);
    }

    pub(crate) fn poll_recording_finalization(&mut self, ui_time: f64) {
        let Some(job) = &self.recording.finalization else {
            return;
        };
        let result = match job.finished.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            result => result,
        };
        let generation = job.generation;
        self.complete_recording_finalization(generation, result.ok(), ui_time);
    }

    fn complete_recording_finalization(
        &mut self,
        generation: u64,
        result: Option<Vec<FinalizedTake>>,
        ui_time: f64,
    ) {
        self.recording.finalization = None;
        let save = self.recording.save_after_finalization.take();
        match result {
            Some(results) if generation == self.project_generation => {
                self.land_finalized_recordings(results, ui_time);
                if let Some(before_action) = save {
                    if self.recording.unsaved_takes.is_empty() {
                        self.finish_auto_write(ui_time);
                        self.save_project_or_pick(before_action, ui_time);
                    } else {
                        self.files.pending_action = None;
                    }
                }
            }
            Some(results) => {
                // The project was replaced while the worker was publishing.
                // The clips belong to the old project, but the audio is still
                // the only copy of the performance: park every take in the
                // banner instead of dropping the in-memory buffer or leaving
                // an unreferenced file behind.
                self.park_finalized_recordings(results, ui_time);
            }
            None => {
                self.files.pending_action = None;
                self.set_status("Recording finalization exited unexpectedly; check Recovered Takes after restarting", true, ui_time);
            }
        }
        // The take's start tick and loop span were measured against the
        // record-start tempo/loop; only now may editors move them again.
        self.recording.timing_lock = None;
    }

    /// Keeps every finished take recoverable when the project it was recorded
    /// into is no longer current. Published media becomes a parked file; a
    /// take that only exists in the journal or in memory keeps that source.
    fn park_finalized_recordings(&mut self, results: Vec<FinalizedTake>, ui_time: f64) {
        let count = results.len();
        for FinalizedTake {
            mut take,
            media,
            warning: _,
        } in results
        {
            if let Some(PublishedTake { path, .. }) = media {
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
            }
            self.recording.unsaved_takes.push(take);
        }
        if count > 0 {
            self.set_status(
                "The project changed while finalizing; recorded audio is parked in the banner above",
                true,
                ui_time,
            );
        }
    }

    fn land_finalized_recordings(&mut self, results: Vec<FinalizedTake>, ui_time: f64) {
        if results.is_empty() {
            self.set_status("Recording stopped (no audio captured)", false, ui_time);
            return;
        }
        let before = self.project.clone();
        let mut warning = None;
        let mut landed = false;
        // Landed takes keep their journal + manifest until the project
        // edit is persisted in a recovery snapshot (see below).
        let mut landed_takes: Vec<UnsavedTake> = Vec::new();
        for FinalizedTake {
            mut take,
            media,
            warning: take_warning,
        } in results
        {
            if let Some(message) = take_warning {
                warning = Some(message);
            }
            if let Some(media) = media {
                match self.place_audio_take(
                    take.track_id,
                    take.start_tick,
                    take.sample_rate,
                    take.dropped,
                    &take.take_offsets,
                    take.loop_span,
                    media,
                    ui_time,
                ) {
                    Ok(()) => {
                        landed = true;
                        landed_takes.push(take);
                        continue;
                    }
                    Err(TakeCommitError::Orphan(path)) => {
                        take.remove_recovery();
                        take.source = ParkedSamples::File {
                            path,
                            offset_ms: 0.0,
                        };
                    }
                    Err(TakeCommitError::Nothing) => unreachable!("placement has published media"),
                }
            }
            self.recording.unsaved_takes.push(take);
        }
        if landed {
            self.sync_audio_clips_to_engine();
            self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
            // Persist before releasing the journal/manifests: a crash from
            // here on recovers placement from the snapshot instead of
            // stranding the published WAV. If the snapshot could not be
            // written, dropping the takes without discarding leaves both
            // journal and manifest for startup reconciliation.
            // Only the synchronous write's own confirmation counts: a
            // snapshot file left by an older state must not release these
            // manifests before the landed placement is durable.
            let persisted = self.write_recovery_now(ui_time);
            for take in landed_takes {
                if persisted {
                    take.discard();
                }
            }
        }
        if !self.recording.unsaved_takes.is_empty() {
            warning.get_or_insert_with(|| {
                "Recording could not be placed or saved. Use Retry, Save Take As, or Discard."
                    .to_owned()
            });
        }
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
    }

    fn recording_destination(&self, track_id: u64) -> Option<RecordingDestination> {
        let track = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())?;
        let name: String = track
            .name
            .chars()
            .take(80)
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        Some(RecordingDestination {
            dir: recordings_dir(self.current_project_path.as_deref()),
            name: format!("{} {stamp}.wav", name.trim()),
        })
    }

    /// Writes `samples` to a WAV file and places them as an audio clip at
    /// `start_tick`. With `forced_path` the picker already confirmed the
    /// destination; `forced_overwrite` carries that consent into the atomic
    /// write (project-media destinations are refused by the caller).
    /// Otherwise a fresh take filename is picked and existing takes are
    /// never clobbered. When `journal_path` is given (and its offset is
    /// already applied, i.e. `offset_ms == 0`), the finished journal WAV is
    /// adopted by moving it instead of re-encoding the take.
    #[allow(clippy::too_many_arguments)]
    fn commit_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        samples: &[f32],
        sample_rate: u32,
        dropped: u64,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        journal_path: Option<&std::path::Path>,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        // Validate placement before writing any WAV: the target track may
        // have been deleted/frozen while recording (the delete/freeze
        // guards only cover the primary session track). Callers park the
        // samples in memory on failure, so nothing is lost — but a WAV
        // written here first would be orphaned by every failed retry.
        if !self
            .project
            .track(track_id)
            .is_some_and(|track| track.accepts_clips())
        {
            self.set_status(
                "Recording couldn't be saved — its track no longer accepts clips",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Nothing);
        }
        let destination = self
            .recording_destination(track_id)
            .expect("validated track");
        let (media, warning) = publish_take(
            &destination,
            forced_path,
            forced_overwrite,
            journal_path,
            sample_rate,
            samples,
        )
        .map_err(|message| {
            self.set_status(message, true, ui_time);
            TakeCommitError::Nothing
        })?;
        self.place_audio_take(
            track_id,
            start_tick,
            sample_rate,
            dropped,
            take_offsets,
            loop_span,
            media,
            ui_time,
        )?;
        self.sync_audio_clips_to_engine();
        if let Some(message) = warning {
            self.set_status(message, true, ui_time);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn place_audio_take(
        &mut self,
        track_id: u64,
        start_tick: u64,
        sample_rate: u32,
        dropped: u64,
        take_offsets: &[f64],
        loop_span: Option<(u64, u64)>,
        media: PublishedTake,
        ui_time: f64,
    ) -> Result<(), TakeCommitError> {
        let PublishedTake {
            path,
            decoded,
            frames,
        } = media;
        let Some(track) = self
            .project
            .track(track_id)
            .filter(|track| track.accepts_clips())
        else {
            return Err(TakeCommitError::Orphan(path));
        };
        let track_name = track.name.clone();
        let tempo = self.project.tempo_map();
        let (clip_start_tick, length_ticks, window_secs) = match loop_span {
            Some((span_start, span_len)) => (
                span_start,
                span_len.max(1),
                tempo.tick_to_seconds(span_start.saturating_add(span_len))
                    - tempo.tick_to_seconds(span_start),
            ),
            None => {
                let end_sample = tempo
                    .tick_to_sample(start_tick, sample_rate)
                    .saturating_add(frames as u64);
                (
                    start_tick,
                    tempo
                        .sample_to_tick(end_sample, sample_rate)
                        .saturating_sub(start_tick)
                        .max(1),
                    frames as f64 / f64::from(sample_rate),
                )
            }
        };
        let Some(clip_id) = self.project.add_audio_clip(
            track_id,
            format!("{track_name} Take"),
            path.to_string_lossy(),
            clip_start_tick,
            length_ticks,
        ) else {
            // The take file exists but the clip could not be placed: hand it
            // back so the caller can park the file instead of leaking it.
            self.set_status(
                "Recording couldn't be placed — the take is parked in the banner above",
                true,
                ui_time,
            );
            return Err(TakeCommitError::Orphan(path));
        };
        if let Some(clip) = self.project.audio_clip_mut(track_id, clip_id) {
            clip.source_window_secs = Some(window_secs);
            if !take_offsets.is_empty() {
                clip.takes = take_offsets
                    .iter()
                    .enumerate()
                    .map(|(index, offset_secs)| daw_core::AudioTake {
                        name: format!("Take {}", index + 1),
                        file_path: path.to_string_lossy().into_owned(),
                        offset_secs: *offset_secs,
                    })
                    .collect();
                clip.active_take = clip.takes.len() - 1;
                clip.offset_secs = *take_offsets.last().unwrap_or(&0.0);
            }
        }
        self.audio_cache.insert(path, decoded);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Audio(clip_id));
        let secs = frames as f64 / f64::from(sample_rate);
        if dropped > 0 {
            self.set_status(
                format!("Recorded {secs:.1} s of audio; {dropped} frames were lost while the app was busy and replaced with silence"),
                true,
                ui_time,
            );
        } else {
            self.set_status(
                format!("Recorded {secs:.1} s of audio onto “{track_name}”"),
                false,
                ui_time,
            );
        }
        Ok(())
    }

    /// Discards every parked take, deleting its WAV. Only for an explicit
    /// user Discard (the file is otherwise left for recovery).
    pub(super) fn discard_unsaved_takes(&mut self) {
        for take in self.recording.unsaved_takes.drain(..) {
            take.discard();
        }
    }

    /// Retries committing the parked failed take to a fresh take filename.
    pub(super) fn retry_unsaved_take(&mut self, ui_time: f64) -> bool {
        self.commit_unsaved_take(None, false, ui_time)
    }

    /// Commits the parked failed take to a picker-chosen path. The
    /// destination is refused when it is project media (active or inactive
    /// takes, the project file, or a mounted plug-in bundle); the take
    /// stays parked so it can be retried elsewhere.
    pub(super) fn commit_unsaved_take_to(
        &mut self,
        path: &std::path::Path,
        overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if let Err(err) = crate::project_files::check_destination(
            &self.project,
            path,
            self.current_project_path.as_deref(),
        ) {
            self.set_status(
                format!("Can't save the recording there: {err}"),
                true,
                ui_time,
            );
            return false;
        }
        self.commit_unsaved_take(Some(path), overwrite, ui_time)
    }

    fn commit_unsaved_take(
        &mut self,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> bool {
        if forced_path.is_some() {
            // Save Take As lands the first parked take at the chosen path;
            // any others stay parked for Retry/Discard.
            if self.recording.unsaved_takes.is_empty() {
                return false;
            }
            let take = self.recording.unsaved_takes.remove(0);
            return match self.try_commit_parked_take(take, forced_path, forced_overwrite, ui_time) {
                Ok(()) => true,
                Err(take) => {
                    self.recording.unsaved_takes.insert(0, *take);
                    self.set_status(
                        "Still couldn't save the recording — Retry, Save Take As…, or Discard",
                        true,
                        ui_time,
                    );
                    false
                }
            };
        }
        // Retry lands every parked take; failures stay parked (in order)
        // for another Retry / Save Take As / Discard.
        let parked = std::mem::take(&mut self.recording.unsaved_takes);
        let mut remaining = Vec::new();
        let mut all_ok = true;
        for take in parked {
            match self.try_commit_parked_take(take, None, false, ui_time) {
                Ok(()) => {}
                Err(take) => {
                    remaining.push(*take);
                    all_ok = false;
                }
            }
        }
        self.recording.unsaved_takes = remaining;
        if !all_ok {
            self.set_status(
                "Still couldn't save the recording — Retry, Save Take As…, or Discard",
                true,
                ui_time,
            );
        }
        all_ok && self.recording.unsaved_takes.is_empty()
    }

    /// Commits one parked take (one undo step on success), returning it
    /// for re-parking on failure. A take parked as a finished WAV is read
    /// back here (never kept in RAM while it waits) and its record offset
    /// is applied before placing it.
    fn try_commit_parked_take(
        &mut self,
        mut take: UnsavedTake,
        forced_path: Option<&std::path::Path>,
        forced_overwrite: bool,
        ui_time: f64,
    ) -> Result<(), Box<UnsavedTake>> {
        let before = self.project.clone();
        let (samples, journal_path) = match &take.source {
            ParkedSamples::Memory(samples) => {
                (std::borrow::Cow::Borrowed(samples.as_slice()), None)
            }
            ParkedSamples::File { path, offset_ms } => match read_parked_take(path) {
                Ok(mut samples) => {
                    if *offset_ms != 0.0 {
                        apply_record_offset(&mut samples, *offset_ms, take.sample_rate);
                    }
                    // Only an unadjusted journal can be adopted by move.
                    let journal = (*offset_ms == 0.0).then_some(path.as_path());
                    (std::borrow::Cow::Owned(samples), journal)
                }
                Err(err) => {
                    self.set_status(
                        format!(
                            "Couldn't read the parked recording at {}: {err}",
                            path.display()
                        ),
                        true,
                        ui_time,
                    );
                    return Err(Box::new(take));
                }
            },
        };
        let result = self.commit_audio_take(
            take.track_id,
            take.start_tick,
            &samples,
            take.sample_rate,
            take.dropped,
            forced_path,
            forced_overwrite,
            &take.take_offsets,
            take.loop_span,
            journal_path,
            ui_time,
        );
        match result {
            Ok(()) => {
                self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
                // Release the journal/manifest only once the placement is
                // confirmed in a recovery snapshot. On failure the take is
                // dropped without discarding: its manifest stays for
                // startup reconciliation and the next snapshot retries.
                if self.write_recovery_now(ui_time) {
                    take.discard();
                }
                Ok(())
            }
            Err(TakeCommitError::Orphan(path)) => {
                // The take is now a file; park that file (not a duplicate
                // in-memory copy) so a second placement failure loses
                // nothing and pins no audio in RAM.
                take.remove_recovery();
                take.source = ParkedSamples::File {
                    path,
                    offset_ms: 0.0,
                };
                Err(Box::new(take))
            }
            Err(TakeCommitError::Nothing) => Err(Box::new(take)),
        }
    }

    /// Banner for parked failed takes: retry the saves, pick a destination
    /// for the first take, or discard them all. Shown at the top of the
    /// central panel.
    pub(super) fn draw_unsaved_take_banner(&mut self, ui: &mut egui::Ui, ui_time: f64) {
        if self.recording.unsaved_takes.is_empty() {
            return;
        }
        let parked_count = self.recording.unsaved_takes.len();
        egui::Frame::new()
            .fill(crate::theme::role::DANGER_CONTAINER)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    use crate::theme::Button;
                    ui.label(
                        egui::RichText::new(if parked_count == 1 {
                            "A recording couldn't be saved.".to_owned()
                        } else {
                            format!("{parked_count} recordings couldn't be saved.")
                        })
                        .color(crate::theme::role::ON_DANGER_CONTAINER),
                    );
                    if ui.add(Button::primary("Retry").small()).clicked() {
                        self.retry_unsaved_take(ui_time);
                    }
                    if ui.add(Button::new("Save Take As…").small()).clicked() {
                        self.files.picker = Some(crate::project_files::FilePicker::SaveTakeAs);
                    }
                    if ui.add(Button::danger("Discard").small()).clicked() {
                        self.discard_unsaved_takes();
                        self.set_status(
                            if parked_count == 1 {
                                "Discarded the unsaved recording".to_owned()
                            } else {
                                format!("Discarded {parked_count} unsaved recordings")
                            },
                            false,
                            ui_time,
                        );
                    }
                });
            });
        ui.add_space(4.0);
    }

    /// Keeps loop and tempo at their record-start values while a take is in
    /// progress or its asynchronous finalization is still placing the file.
    /// Engine commands are already pinned in `send_command`; this restores
    /// the model if any editor (ruler drag, Ctrl+L, tempo lane, …) changed
    /// it, so the take is never measured against a moved loop or a different
    /// tempo, and the UI shows what the engine plays.
    pub(super) fn enforce_timing_lock(&mut self, ui_time: f64) {
        if self.recording.session.is_none() && !self.recording.is_finalizing() {
            self.recording.timing_lock = None;
            return;
        }
        let current = TimingLock::of(&self.project);
        let Some(lock) = &self.recording.timing_lock else {
            self.recording.timing_lock = Some(current);
            return;
        };
        if *lock == current {
            return;
        }
        let lock = lock.clone();
        let edited_tempo = self.project.tempo_map();
        self.project.transport.loop_region = lock.loop_region;
        self.project.transport.bpm = lock.bpm;
        self.project.tempo_points = lock.tempo_points;
        self.project.transport.time_signature = lock.signature;
        self.project.signature_points = lock.signature_points;
        // A tempo edit retimed audio clips; undo that against the restored map.
        self.project.retime_audio_for_tempo(&edited_tempo);
        self.sync_project_to_engine(false, Some(ui_time));
        self.update_dirty_state();
        self.set_status(
            "Loop, tempo and meter are locked while recording",
            true,
            ui_time,
        );
    }

    pub(super) fn poll_recording(&mut self, ctx: &egui::Context, ui_time: f64) {
        self.poll_midi_learn_gesture(ui_time);
        self.update_live_input(ui_time);
        self.enforce_timing_lock(ui_time);
        if self.recording.live_input.is_some() {
            // Keep the input drained and its meter moving.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if let Some(output) = &mut self.midi_output {
            output.poll();
        }
        let mut hw_events = Vec::new();
        if let Some(midi_host) = &mut self.midi.host {
            midi_host.drain_recorded_events(&mut hw_events);
        }

        let engine_playing = self.latest_telemetry.is_some_and(|t| t.playing);
        let playhead = self.transport.playhead_tick;
        let mut finish_count_in = None;
        if let Some(session) = &mut self.recording.session {
            ctx.request_repaint_after(Duration::from_millis(16));
            if let RecordPhase::CountIn {
                start_tick,
                seen_stopped,
                ..
            } = &mut session.phase
            {
                if !engine_playing {
                    *seen_stopped = true;
                    *start_tick = playhead;
                } else if *seen_stopped {
                    finish_count_in = Some(*start_tick);
                }
            }
        }

        if let Some(start_tick) = finish_count_in
            && let Some(session) = &mut self.recording.session
        {
            let loop_len_ticks = {
                let region = self.project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    region.length_ticks()
                } else {
                    0
                }
            };
            let (punch_in_tick, punch_out_tick) = self
                .recording
                .pending_punch
                .take()
                .unwrap_or((start_tick, None));
            if punch_in_tick > start_tick {
                session.phase = RecordPhase::PreRoll {
                    punch_in_tick,
                    punch_out_tick,
                };
                self.set_status("Pre-roll…", false, ui_time);
            } else {
                session.phase = RecordPhase::Recording {
                    start_tick: punch_in_tick,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks,
                    wrap_count: 0,
                    last_raw_tick: punch_in_tick,
                    prev_playhead_tick: punch_in_tick,
                    audio_pass_frames: Vec::new(),
                };
                self.recording.punch_out_tick = punch_out_tick;
                let source = if session.audio.is_some() {
                    "audio"
                } else {
                    "MIDI"
                };
                self.set_status(format!("Recording {source}…"), false, ui_time);
            }
        }
        // Pre-roll ends exactly at the punch-in tick; punch-out stops the take.
        let playhead = self.transport.playhead_tick;
        if let Some(session) = &mut self.recording.session
            && let RecordPhase::PreRoll {
                punch_in_tick,
                punch_out_tick,
            } = session.phase
            && playhead >= punch_in_tick
        {
            let loop_len_ticks = {
                let region = self.project.transport.loop_region;
                if region.enabled && region.is_valid() {
                    region.length_ticks()
                } else {
                    0
                }
            };
            session.phase = RecordPhase::Recording {
                start_tick: punch_in_tick,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks,
                wrap_count: 0,
                last_raw_tick: punch_in_tick,
                prev_playhead_tick: punch_in_tick,
                audio_pass_frames: Vec::new(),
            };
            self.recording.punch_out_tick = punch_out_tick;
            let source = if session.audio.is_some() {
                "audio"
            } else {
                "MIDI"
            };
            self.set_status(format!("Recording {source}…"), false, ui_time);
        }
        self.capture_audio_input();
        self.process_recording_batch(&mut hw_events, ui_time);
    }

    /// Each port drains into its own run. Process in time order, including
    /// any events just before a punch-out or a learned transport command.
    fn process_recording_batch(&mut self, events: &mut [(TaggedMidiEvent, u64)], ui_time: f64) {
        self.poll_loop_wraps();
        if !events.is_empty() {
            events.sort_by_key(|&(_, at_ns)| at_ns);
            let connected = self.connected_midi_inputs();
            let tempo = self.project.tempo_map();
            for &(tagged, at_ns) in events.iter() {
                if !self.handle_midi_learn(&tagged, ui_time) {
                    self.apply_midi_mappings(&tagged, ui_time);
                }
                let Some(RecordSession {
                    track_id,
                    phase:
                        RecordPhase::Recording {
                            start_tick,
                            wrap_count,
                            loop_len_ticks,
                            ..
                        },
                    audio,
                }) = self.recording.session.as_ref()
                else {
                    self.retro.push(tagged.event, at_ns, self.retro_song_tick());
                    continue;
                };
                if audio.is_some() {
                    continue;
                }
                let Some(track) = self.project.track(*track_id) else {
                    continue;
                };
                let mask =
                    crate::midi_input::in_port_mask(&connected, track.midi_input_port.as_deref());
                let bit = 1_u8.checked_shl(u32::from(tagged.port_index)).unwrap_or(0);
                if mask & bit == 0
                    || track
                        .midi_input_channel
                        .is_some_and(|ch| ch != tagged.channel)
                {
                    continue;
                }
                let tick = self.hardware_midi_tick(at_ns, &tempo, *wrap_count, *loop_len_ticks);
                if let Some(rel) = tick.checked_sub(*start_tick) {
                    let source = MidiSource::Hardware {
                        port: tagged.port_index,
                        channel: tagged.channel,
                    };
                    self.record_midi_event(source, tagged.event, rel);
                }
            }
        }
        if self.reached_punch_out() {
            self.finish_recording_as_edit(ui_time);
        }
    }

    fn reached_punch_out(&self) -> bool {
        let Some(end) = self.recording.punch_out_tick else {
            return false;
        };
        let Some(RecordPhase::Recording {
            wrap_count,
            loop_len_ticks,
            ..
        }) = self
            .recording
            .session
            .as_ref()
            .map(|session| &session.phase)
        else {
            return false;
        };
        self.transport
            .playhead_tick
            .saturating_add(wrap_count.saturating_mul(*loop_len_ticks))
            >= end
    }

    /// Extrapolate backwards on the *previous* pass if the engine wrapped
    /// during this UI frame. Convert to ticks only after restoring the
    /// sample position so tempo changes inside the loop remain accurate.
    fn hardware_midi_tick(
        &self,
        at_ns: u64,
        tempo: &TempoMap,
        mut pass: u64,
        loop_len: u64,
    ) -> u64 {
        let raw = if let Some(t) = self.latest_telemetry
            && let Some(mut sample) = heard_sample(&t, at_ns)
        {
            if pass > 0 {
                let region = self.project.transport.loop_region;
                let start = tempo.tick_to_sample(region.start_tick, t.sample_rate) as f64;
                let span = tempo.tick_to_sample(region.end_tick, t.sample_rate) as f64 - start;
                if sample < start && span > 0.0 {
                    let back = (((start - sample) / span).ceil() as u64).min(pass);
                    sample += back as f64 * span;
                    pass -= back;
                }
            }
            let sample = sample.max(0.0) as u64;
            let nearest = tempo.sample_to_tick(sample, t.sample_rate);
            // Use the same rounded frame as playback for the exclusive
            // punch end. Flooring fractional ticks can admit that frame.
            if self.recording.punch_out_tick
                == Some(nearest.saturating_add(pass.saturating_mul(loop_len)))
                && sample < tempo.tick_to_sample(nearest, t.sample_rate)
            {
                nearest.saturating_sub(1)
            } else {
                nearest
            }
        } else {
            self.transport.playhead_tick
        };
        raw.saturating_add(pass.saturating_mul(loop_len))
    }

    /// Turns the most recent played-but-not-recorded phrase into a MIDI clip
    /// on the armed (or selected) track.
    pub(crate) fn capture_retrospective_midi(&mut self, ui_time: f64) {
        let meter = self.project.signature_map();
        let ticks_per_bar = meter.at(self.transport.playhead_tick).ticks_per_bar();
        let phrase = self.retro.phrase(ticks_per_bar);
        if !phrase
            .iter()
            .any(|e| matches!(e.event, LiveMidiEvent::NoteOn { .. }))
        {
            self.set_status("Play a phrase first, then Capture it", true, ui_time);
            return;
        }
        let Some(track_id) = self
            .project
            .tracks
            .iter()
            .find(|t| t.armed && t.accepts_clips())
            .map(|t| t.id)
            .or_else(|| {
                self.active_track_id().filter(|id| {
                    self.project
                        .track(*id)
                        .is_some_and(daw_core::Track::accepts_clips)
                })
            })
            .or_else(|| {
                self.project
                    .tracks
                    .iter()
                    .find(|t| t.accepts_clips())
                    .map(|t| t.id)
            })
        else {
            self.set_status("No track available for the captured phrase", true, ui_time);
            return;
        };

        let tempo = self.project.tempo_map();
        let playhead = self.transport.playhead_tick;
        let anchor_tick = meter.floor(playhead, self.timeline.snap);
        let first_ns = phrase.first().map_or(0, |e| e.at_ns);
        let tick_of = |event: &RetroEvent| -> u64 {
            if let Some(tick) = event.song_tick {
                tick
            } else {
                let delta_secs = event.at_ns.saturating_sub(first_ns) as f64 / 1e9;
                tempo.seconds_to_tick(tempo.tick_to_seconds(anchor_tick) + delta_secs)
            }
        };

        // Pair note on/off per pitch (FIFO), collecting controls along the way.
        let mut open: HashMap<u8, Vec<(u64, u8)>> = HashMap::new();
        let mut notes: Vec<MidiNote> = Vec::new();
        let mut controls: Vec<MidiControlPoint> = Vec::new();
        let mut last_tick = anchor_tick;
        for event in &phrase {
            let tick = tick_of(event);
            last_tick = last_tick.max(tick);
            match event.event {
                LiveMidiEvent::NoteOn { pitch, velocity } => {
                    open.entry(pitch).or_default().push((tick, velocity));
                }
                LiveMidiEvent::NoteOff { pitch } => {
                    if let Some(stack) = open.get_mut(&pitch)
                        && let Some((start, velocity)) = stack.first().copied()
                    {
                        stack.remove(0);
                        notes.push(MidiNote {
                            id: 0,
                            pitch,
                            velocity: velocity.clamp(1, 127),
                            start_tick: start,
                            duration_ticks: tick.saturating_sub(start).max(60),
                        });
                    }
                }
                LiveMidiEvent::ControlChange { cc, value } => {
                    let kind = MidiControlKind::ControlChange(cc);
                    if kind.is_persistable() {
                        controls.push(MidiControlPoint {
                            id: 0,
                            tick,
                            kind,
                            value: kind.clamp_value(i16::from(value)),
                        });
                    }
                }
                LiveMidiEvent::PitchBend(bend) => {
                    controls.push(MidiControlPoint {
                        id: 0,
                        tick,
                        kind: MidiControlKind::PitchBend,
                        value: MidiControlKind::PitchBend.clamp_value(bend),
                    });
                }
                LiveMidiEvent::AllNotesOff => {
                    for (pitch, stack) in open.iter_mut() {
                        for (start, velocity) in stack.drain(..) {
                            notes.push(MidiNote {
                                id: 0,
                                pitch: *pitch,
                                velocity: velocity.clamp(1, 127),
                                start_tick: start,
                                duration_ticks: tick.saturating_sub(start).max(60),
                            });
                        }
                    }
                }
            }
        }
        // Close still-open notes at the phrase end.
        for (pitch, stack) in open {
            for (start, velocity) in stack {
                notes.push(MidiNote {
                    id: 0,
                    pitch,
                    velocity: velocity.clamp(1, 127),
                    start_tick: start,
                    duration_ticks: last_tick.saturating_sub(start).max(60),
                });
            }
        }
        if notes.is_empty() {
            self.set_status("No complete notes in the captured phrase", true, ui_time);
            return;
        }
        let first_tick = notes
            .iter()
            .map(|n| n.start_tick)
            .min()
            .unwrap_or(anchor_tick);
        let end_tick = notes
            .iter()
            .map(|n| n.start_tick.saturating_add(n.duration_ticks))
            .max()
            .unwrap_or(first_tick + 1)
            .max(last_tick + 1);

        let before = self.project.clone();
        let Some(clip_id) = self.project.add_clip(
            track_id,
            "Captured Phrase",
            first_tick,
            (end_tick - first_tick).max(1),
        ) else {
            self.set_status(
                "Could not create a clip for the captured phrase",
                true,
                ui_time,
            );
            return;
        };
        for note in &mut notes {
            note.id = self.project.allocate_id();
            note.start_tick -= first_tick;
        }
        for point in &mut controls {
            point.id = self.project.allocate_id();
            point.tick = point.tick.saturating_sub(first_tick);
        }
        if let Some(clip) = self.project.clip_mut(track_id, clip_id) {
            clip.notes = notes;
            clip.control_events = controls;
            clip.control_events
                .sort_by_key(|p| (p.tick, p.kind.order_key()));
        }
        self.commit_recorded_edit(&before, crate::edit::Sync::NONE);
        self.selected_track_id = Some(track_id);
        self.selected_clip = Some(SelectedClip::Midi(clip_id));
        self.sync_sequence_to_engine();
        self.retro.clear();
        self.set_status("Captured the played phrase as a MIDI clip", false, ui_time);
    }

    pub(super) fn release_all_live_inputs(&mut self) {
        let mut cmds = Vec::new();
        for (_, (track_id, pitch)) in self.qwerty_held.drain() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.mouse_held_note.take() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        if let Some((track_id, pitch)) = self.piano_roll.cancel_active_drag() {
            cmds.push(Command::NoteOff { track_id, pitch });
        }
        for cmd in cmds {
            self.send_command(cmd);
        }
    }

    pub(super) fn panic_all_notes(&mut self) {
        self.qwerty_held.clear();
        self.mouse_held_note = None;
        let _ = self.piano_roll.cancel_active_drag();
        self.send_command(Command::AllNotesOff);
    }
}

/// Recording target: the armed clip-accepting track, else the selected
/// track when it can accept clips. Group/return/frozen selections are
/// refused by name instead of silently capturing into a track that cannot
/// hold the take.
fn recording_target(project: &Project, selected: Option<u64>) -> Result<u64, &'static str> {
    if let Some(track) = project.tracks.iter().find(|t| t.armed && t.accepts_clips()) {
        return Ok(track.id);
    }
    let Some(id) = selected else {
        return Err("Arm an instrument track to record");
    };
    match project.track(id) {
        Some(track) if track.is_frozen() => Err("Unfreeze the track before recording"),
        Some(track) if track.accepts_clips() => Ok(id),
        Some(_) => Err("Group and return tracks can't record: select an instrument track"),
        None => Err("Arm an instrument track to record"),
    }
}

/// Arms or disarms one track, leaving other armed tracks alone.
pub(crate) fn set_track_armed(project: &mut Project, track_id: u64, armed: bool) {
    // Return/frozen/group tracks have no input to record.
    let armed = armed
        && project
            .track(track_id)
            .is_some_and(daw_core::Track::accepts_clips);
    if let Some(track) = project.track_mut(track_id) {
        track.armed = armed;
    }
}

/// Arms only `track_id` (Alt-click on the record button).
pub(crate) fn set_track_armed_exclusive(project: &mut Project, track_id: u64, armed: bool) {
    if armed {
        for track in &mut project.tracks {
            track.armed = false;
        }
    }
    set_track_armed(project, track_id, armed);
}

/// Clears stale arm flags on tracks that can no longer record; multiple armed
/// tracks are allowed (simultaneous multi-track recording).
pub(crate) fn normalize_armed_tracks(project: &mut Project) {
    for track in &mut project.tracks {
        if track.armed && !track.accepts_clips() {
            track.armed = false;
        }
    }
}

fn finalize_take(
    stopped: StoppedTake,
    settings: &FinalizeSettings,
    publish: bool,
) -> Option<FinalizedTake> {
    let StoppedTake {
        track_id,
        audio,
        pass_frames,
        destination,
    } = stopped;
    let (dropped, stream_errors) = settings.input_counters.map_or((0, 0), |(dropped, errors)| {
        (
            dropped.saturating_sub(audio.dropped_at_start),
            errors.saturating_sub(audio.errors_at_start),
        )
    });
    let total_frames_before = audio.captured_frames() as usize;
    let AudioTake {
        mut samples,
        sample_rate,
        journal,
        journal_error,
        ..
    } = audio;
    if total_frames_before == 0 {
        return None;
    }
    // `samples` is now only the not-yet-journaled tail; the journal file
    // holds the captured prefix. Finishing flushes the tail, then
    // publication splices from disk (bounded memory) instead of
    // re-encoding a whole-take RAM buffer.
    let recovery = journal.map(|journal| {
        if publish {
            // Bounded: a stalled storage device parks the take instead of
            // wedging finalization (and every guard waiting on it) forever.
            journal.finish_keep_timeout(&mut samples, std::time::Duration::from_secs(30))
        } else {
            journal.keep_queued()
        }
    });
    let complete = recovery.as_ref().filter(|journal| journal.complete);
    let mut warning = recovery
        .as_ref()
        .and_then(|journal| journal.error.clone())
        .or(journal_error)
        .or_else(|| {
            (recovery.is_some() && complete.is_none())
                .then(|| "Recording journal is incomplete".to_owned())
        });
    let mut offset_ms = settings.offset_ms;
    let mut offset_frames = (f64::from(offset_ms) * f64::from(sample_rate) / 1000.0).round() as i64;
    if offset_frames >= total_frames_before as i64 {
        offset_ms = 0.0;
        offset_frames = 0;
        warning.get_or_insert_with(|| {
            "The record offset exceeded the take length. The original audio was kept.".to_owned()
        });
    }
    let frames =
        (total_frames_before as i64 - offset_frames.max(0) + (-offset_frames).max(0)) as usize;
    let mut take_offsets = Vec::new();
    if settings.loop_span.is_some() {
        let rate = f64::from(sample_rate.max(1));
        take_offsets.push(0.0);
        for frame in pass_frames {
            let frame = (frame as i64 - offset_frames).max(0) as usize;
            let seconds = frame as f64 / rate;
            if frame < frames
                && take_offsets
                    .last()
                    .is_some_and(|previous| seconds > *previous)
            {
                take_offsets.push(seconds);
            }
        }
    }
    let mut media = None;
    if let Some(destination) = destination.filter(|_| publish) {
        let published = match &recovery {
            // Journaled takes publish from disk (move or splice), never
            // from a whole-take RAM buffer. An incomplete journal parks
            // as its durable prefix file below instead of publishing.
            Some(journal) if complete.is_some() => {
                publish_journal_take(&destination, journal, sample_rate, offset_frames)
            }
            Some(_) => Err("Recording journal is incomplete; the take was parked \
                 (see Recovered Takes after restarting)"
                .to_owned()),
            // No journal (tests / no data dir): the pending tail is the
            // whole take, published the original in-memory way.
            None => {
                apply_record_offset(&mut samples, offset_ms, sample_rate);
                publish_take(&destination, None, false, None, sample_rate, &samples)
            }
        };
        match published {
            Ok((published, cleanup_warning)) => {
                media = Some(published);
                warning = warning.or(cleanup_warning);
            }
            Err(err) => {
                warning = Some(match warning {
                    Some(warning) => format!("{err}. {warning}"),
                    None => err,
                })
            }
        }
    }
    // Transaction manifest: durable placement metadata for the published
    // WAV, written before completion reaches the UI and removed only
    // after the referencing project/snapshot is persisted (see
    // `land_finalized_recordings`). Skipped without a journal (tests).
    if let (Some(published), Some(journal)) = (&media, &recovery) {
        let manifest = RecordingManifest {
            published_path: published.path.clone(),
            track_id,
            start_tick: settings.start_tick,
            sample_rate,
            loop_span: settings.loop_span,
            take_offsets: take_offsets.clone(),
            project_path: settings.project_path.clone(),
            parts: journal.parts.clone(),
        };
        if let Err(err) = write_manifest(&journal.path, &manifest) {
            warning.get_or_insert_with(|| {
                format!("Recording saved, but its recovery manifest could not be written: {err}")
            });
        }
    }
    if stream_errors > 0 {
        warning.get_or_insert_with(|| format!("The audio input reported {stream_errors} error(s) during the take. The recording may be incomplete."));
    }
    let source = if media.is_some() {
        ParkedSamples::Memory(Vec::new())
    } else if let Some(journal) = &recovery {
        // Parked as the journal file (durable prefix; on a stalled-disk
        // timeout the unsent tail beyond the writer queue is the part
        // that cannot be recovered — the warning above says so).
        ParkedSamples::File {
            path: journal
                .parts
                .first()
                .cloned()
                .unwrap_or_else(|| journal.path.clone()),
            offset_ms,
        }
    } else {
        ParkedSamples::Memory(samples)
    };
    Some(FinalizedTake {
        take: UnsavedTake {
            track_id,
            start_tick: settings.start_tick,
            source,
            recovery,
            sample_rate,
            dropped,
            take_offsets,
            loop_span: settings.loop_span,
        },
        media,
        warning,
    })
}

/// Publishes a completed journal into the project media folder: adopts
/// the single-part journal by moving it when no offset applies, else
/// stream-splices the parts (skipping/prepending record-offset frames)
/// into a fresh WAV with bounded memory. The decoded buffer comes from
/// decoding the published file through the normal file decoder, so a
/// long take is memory-mapped from its temp decode instead of being
/// loaded back into heap RAM at stop time.
fn publish_journal_take(
    destination: &RecordingDestination,
    journal: &FinishedJournal,
    sample_rate: u32,
    offset_frames: i64,
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path: PathBuf| -> Result<PublishedTake, String> {
        let decoded = daw_engine::decode_audio_file(&path).map_err(|err| err.to_string())?;
        Ok(PublishedTake {
            frames: decoded.frame_count(),
            decoded,
            path,
        })
    };
    if offset_frames == 0
        && journal.parts.len() == 1
        && let Ok(published) = daw_core::file_io::move_file_unique(
            &journal.parts[0],
            &destination.dir,
            &destination.name,
        )
    {
        let warning = published.source_cleanup_error.map(|err| {
            format!(
                "Recording saved. Its recovery copy at {} could not be removed: {err}",
                journal.parts[0].display()
            )
        });
        return Ok((make_media(published.path)?, warning));
    }
    // Move failed (e.g. cross-device): fall through to the splice.
    let skip = offset_frames.max(0) as usize;
    let prepend = (-offset_frames).max(0) as usize;
    let (path, _) = splice_journal_parts(&journal.parts, destination, sample_rate, skip, prepend)?;
    Ok((make_media(path)?, None))
}

/// Stream-copies journal parts into one staged WAV (bounded buffers),
/// dropping `skip_frames` from the front and/or prepending silence.
fn splice_journal_parts(
    parts: &[PathBuf],
    destination: &RecordingDestination,
    sample_rate: u32,
    skip_frames: usize,
    prepend_frames: usize,
) -> Result<(PathBuf, usize), String> {
    std::fs::create_dir_all(&destination.dir)
        .map_err(|err| format!("Could not create {}: {err}", destination.dir.display()))?;
    for _attempt in 0..16 {
        let path = daw_core::file_io::unique_destination(&destination.dir, &destination.name);
        let mut staged = daw_core::file_io::AtomicFile::create(&path)
            .map_err(|err| format!("Could not save the recording to {}: {err}", path.display()))?;
        let written = {
            let out_file = staged
                .file_mut()
                .try_clone()
                .map_err(|err| err.to_string())?;
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: sample_rate.max(1),
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::new(std::io::BufWriter::new(out_file), spec)
                .map_err(|err| err.to_string())?;
            let mut frames = 0_usize;
            let mut silence_left = prepend_frames;
            while silence_left > 0 {
                let n = silence_left.min(8192);
                for _ in 0..n * 2 {
                    writer
                        .write_sample(0.0_f32)
                        .map_err(|err| err.to_string())?;
                }
                frames += n;
                silence_left -= n;
            }
            let mut to_skip = skip_frames;
            for part in parts {
                let mut reader = hound::WavReader::open(part).map_err(|err| err.to_string())?;
                let part_spec = reader.spec();
                if part_spec.channels != 2
                    || part_spec.sample_format != hound::SampleFormat::Float
                    || part_spec.bits_per_sample != 32
                {
                    return Err(format!(
                        "journal part {} has an unexpected WAV layout",
                        part.display()
                    ));
                }
                let mut samples = reader.samples::<f32>();
                loop {
                    let want = if to_skip > 0 {
                        (to_skip * 2).min(16384)
                    } else {
                        16384
                    };
                    let chunk: Vec<f32> = samples
                        .by_ref()
                        .take(want)
                        .collect::<Result<Vec<f32>, _>>()
                        .map_err(|err| err.to_string())?;
                    if chunk.is_empty() {
                        break;
                    }
                    if to_skip > 0 {
                        to_skip = to_skip.saturating_sub(chunk.len() / 2);
                    } else {
                        for sample in &chunk {
                            writer
                                .write_sample(*sample)
                                .map_err(|err| err.to_string())?;
                        }
                        frames += chunk.len() / 2;
                    }
                    if chunk.len() < want {
                        break;
                    }
                }
            }
            writer.finalize().map_err(|err| err.to_string())?;
            frames
        };
        match staged.commit(false) {
            Ok(()) => return Ok((path, written)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

fn publish_take(
    destination: &RecordingDestination,
    forced_path: Option<&Path>,
    forced_overwrite: bool,
    journal: Option<&Path>,
    sample_rate: u32,
    samples: &[f32],
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path| PublishedTake {
        path,
        decoded: daw_engine::recording_to_decoded(sample_rate, samples),
        frames: samples.len() / 2,
    };
    if let Some(journal) = journal
        && forced_path.is_none()
        && let Ok(published) =
            daw_core::file_io::move_file_unique(journal, &destination.dir, &destination.name)
    {
        let warning = published.source_cleanup_error.map(|err| {
            format!(
                "Recording saved. Its recovery copy at {} could not be removed: {err}",
                journal.display()
            )
        });
        // Adopted by move: decode the published file (memory-mapped for
        // long takes) instead of copying the in-RAM samples again. The
        // samples were already read from this WAV by the caller, so on
        // the unexpected decode failure they remain a sound fallback.
        let decoded = daw_engine::decode_audio_file(&published.path)
            .unwrap_or_else(|_| daw_engine::recording_to_decoded(sample_rate, samples));
        let frames = decoded.frame_count();
        return Ok((
            PublishedTake {
                path: published.path,
                decoded,
                frames,
            },
            warning,
        ));
    }
    for _ in 0..16 {
        let path = forced_path.map_or_else(
            || daw_core::file_io::unique_destination(&destination.dir, &destination.name),
            Path::to_owned,
        );
        match daw_engine::write_recording_wav_with_overwrite(
            &path,
            sample_rate,
            samples,
            forced_overwrite,
        ) {
            Ok(()) => return Ok((make_media(path), None)),
            Err(hound::Error::IoError(ref err))
                if forced_path.is_none() && err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

/// Reads a take parked as a 32-bit float stereo WAV back into interleaved
/// samples. Parked journals are written by [`TakeJournal`] with exactly that
/// layout; anything else is reported instead of guessed at. Multi-part
/// journals are concatenated in part order.
fn read_parked_take(path: &std::path::Path) -> Result<Vec<f32>, String> {
    let mut all = Vec::new();
    for part in journal_parts_for(path) {
        let mut reader = hound::WavReader::open(&part).map_err(|err| err.to_string())?;
        let spec = reader.spec();
        if spec.channels != 2
            || spec.sample_format != hound::SampleFormat::Float
            || spec.bits_per_sample != 32
        {
            return Err(format!(
                "expected stereo 32-bit float WAV, found {} channel(s), {} bits {:?}",
                spec.channels, spec.bits_per_sample, spec.sample_format
            ));
        }
        all.extend(
            reader
                .samples::<f32>()
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|err| err.to_string())?,
        );
    }
    Ok(all)
}

/// Cancels interface latency in an interleaved stereo take: a positive offset drops the
/// late start, a negative one pads silence in front.
fn apply_record_offset(samples: &mut Vec<f32>, offset_ms: f32, sample_rate: u32) {
    let offset = (f64::from(offset_ms) * f64::from(sample_rate) / 1000.0).round() as i64;
    if offset > 0 {
        samples.drain(..(offset as usize * 2).min(samples.len()));
    } else if offset < 0 {
        samples.splice(
            0..0,
            std::iter::repeat_n(0.0, offset.unsigned_abs() as usize * 2),
        );
    }
}

/// Frames per peak in the live recording waveform.
pub(crate) const RECORDING_PEAK_FRAMES: usize = 512;

/// Where new takes are written: beside the saved project, else in the data directory.
pub(super) fn recordings_dir(project_path: Option<&std::path::Path>) -> std::path::PathBuf {
    if let Some(path) = project_path
        && let Some(parent) = path.parent()
    {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Project");
        return parent.join(format!("{stem} Recordings"));
    }
    app_settings::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Recordings")
}

/// Reserves a unique path for generated audio. Dropping it discards an unused render.
pub(super) fn reserve_render_path(
    project_path: Option<&std::path::Path>,
    name: &str,
    kind: &str,
) -> std::io::Result<tempfile::TempPath> {
    let dir = std::path::absolute(recordings_dir(project_path))?;
    std::fs::create_dir_all(&dir)?;
    let safe: String = name
        .chars()
        .take(40)
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(tempfile::Builder::new()
        .prefix(&format!("{} {kind} ", safe.trim()))
        .suffix(".wav")
        .tempfile_in(dir)?
        .into_temp_path())
}

fn capture_elapsed_frames(
    t: &TelemetrySnapshot,
    at_ns: u64,
    tempo: &TempoMap,
    start_tick: u64,
    input_rate: u32,
) -> u64 {
    // Converting the current sample to a musical tick and back can
    // move the first drain by half a tick (12 frames at 120 BPM).
    let Some(heard) = heard_sample(t, at_ns) else {
        return 0;
    };
    let start = tempo.tick_to_sample(start_tick, t.sample_rate);
    let elapsed = (heard - start as f64).max(0.0);
    (elapsed * f64::from(input_rate) / f64::from(t.sample_rate.max(1))).round() as u64
}

/// Maps a [`monotonic_ns`] timestamp to the song tick heard at that moment, or `None`
/// when the transport isn't playing.
fn heard_tick(t: &TelemetrySnapshot, at_ns: u64, tempo: &TempoMap) -> Option<u64> {
    let heard = heard_sample(t, at_ns)?;
    Some(tempo.sample_to_tick(heard.max(0.0) as u64, t.sample_rate))
}

fn heard_sample(t: &TelemetrySnapshot, at_ns: u64) -> Option<f64> {
    if !t.playing || t.published_at_ns == 0 {
        return None;
    }
    let rate = f64::from(t.sample_rate.max(1));
    // A frame period rarely spans a whole number of nanoseconds. Round
    // the signed interval once so a timestamp at punch-out cannot truncate
    // to the previous frame (64 frames at 48 kHz = 1,333,333.33 ns).
    let elapsed_ns = i128::from(at_ns) - i128::from(t.published_at_ns);
    let elapsed_frames = (elapsed_ns as f64 * rate / 1e9).round();
    // The block being rendered and the plug-in delay compensation both sit between the
    // playhead and what reaches the speakers.
    let heard = t.playhead_sample as f64 + elapsed_frames
        - f64::from(t.block_frames)
        - f64::from(t.output_latency_frames);
    Some(heard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::SharedTelemetry;

    fn wait_for_recording(app: &mut DawApp) {
        let job = app
            .recording
            .finalization
            .take()
            .expect("async recording job");
        let results = job
            .finished
            .recv_timeout(Duration::from_secs(15))
            .expect("recording job finished");
        app.complete_recording_finalization(job.generation, Some(results), 0.0);
    }

    #[test]
    fn retro_phrase_extracts_latest_continuous_phrase() {
        use daw_core::LiveMidiEvent;
        let mut retro = RetrospectiveMidiBuffer::default();
        // An old phrase, a >4 s gap, then the recent phrase (stopped clock).
        retro.push(
            LiveMidiEvent::NoteOn {
                pitch: 50,
                velocity: 90,
            },
            0,
            None,
        );
        retro.push(LiveMidiEvent::NoteOff { pitch: 50 }, 200_000_000, None);
        retro.push(
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
            10_000_000_000,
            None,
        );
        retro.push(LiveMidiEvent::NoteOff { pitch: 60 }, 10_300_000_000, None);
        assert!(retro.has_notes());
        let phrase = retro.phrase(1_920);
        assert_eq!(phrase.len(), 2, "only the latest phrase survives the gap");
        assert!(matches!(
            phrase[0].event,
            LiveMidiEvent::NoteOn { pitch: 60, .. }
        ));

        // While playing, only the last 8 bars are kept.
        let mut playing = RetrospectiveMidiBuffer::default();
        playing.push(
            LiveMidiEvent::NoteOn {
                pitch: 60,
                velocity: 100,
            },
            0,
            Some(0),
        );
        playing.push(
            LiveMidiEvent::NoteOn {
                pitch: 62,
                velocity: 100,
            },
            500_000_000,
            Some(20_000),
        );
        let phrase = playing.phrase(1_920);
        assert_eq!(phrase.len(), 1, "events older than 8 bars are dropped");
        assert!(matches!(
            phrase[0].event,
            LiveMidiEvent::NoteOn { pitch: 62, .. }
        ));
    }

    #[test]
    fn record_offset_trims_or_pads_whole_stereo_frames() {
        let take: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let mut late = take.clone();
        apply_record_offset(&mut late, 3.0, 1000);
        assert_eq!(late[..2], [6.0, 7.0], "3 ms at 1 kHz drops 3 frames");
        let mut early = take.clone();
        apply_record_offset(&mut early, -2.0, 1000);
        assert_eq!(early.len(), 24);
        assert_eq!(early[..5], [0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut short = take;
        apply_record_offset(&mut short, 500.0, 1000);
        assert!(short.is_empty());
        assert_eq!(
            recordings_dir(Some(std::path::Path::new("/music/Song.overdaw"))),
            std::path::PathBuf::from("/music/Song Recordings")
        );
    }

    #[test]
    fn failed_take_is_parked_and_retry_commits_it() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = std::env::temp_dir().join(format!("overdaw-parked-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Block the recordings directory: its parent is a regular file, so the
        // take write fails and the finished take must be parked, not dropped.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        app.current_project_path = Some(blocker.join("Song.overdaw.json"));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true), "stop queues finalization");
        assert!(app.recording.is_finalizing());
        app.start_recording(0.0);
        assert!(
            app.recording.session.is_none(),
            "start is held until finalization"
        );
        wait_for_recording(&mut app);
        assert!(app.recording.session.is_none(), "transport is unlocked");
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "the take is parked"
        );
        assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());

        // Point the project at a writable folder and retry: the same parked
        // samples land as a clip, with one undo step.
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        let undo_before = app.history.undo_len();
        assert!(app.retry_unsaved_take(0.0));
        assert!(app.recording.unsaved_takes.is_empty());
        assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
        assert_eq!(app.history.undo_len(), undo_before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_switch_during_finalization_parks_the_finished_take() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Old.overdaw.json"));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        // Simulate loading another project while the worker is publishing.
        app.project_generation = app.project_generation.wrapping_add(1);
        wait_for_recording(&mut app);

        assert!(app.project.track(track_id).unwrap().audio_clips.is_empty());
        assert_eq!(app.recording.unsaved_takes.len(), 1);
        let parked = &app.recording.unsaved_takes[0];
        let ParkedSamples::File { path, .. } = &parked.source else {
            panic!("published media must be parked as a file");
        };
        let path = path.clone();
        assert!(path.exists(), "the finished take stays recoverable");
        assert!(!read_parked_take(&path).unwrap().is_empty());
        app.discard_unsaved_takes();
        assert!(!path.exists());
    }

    #[test]
    fn tempo_stays_locked_until_async_finalization_completes() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        app.recording.timing_lock = Some(TimingLock::of(&app.project));
        let locked_bpm = app.project.transport.bpm;
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.1; 4_800 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });

        assert!(!app.finish_recording(0.0, true));
        assert!(app.recording.is_finalizing());
        app.project.transport.bpm = locked_bpm * 2.0;
        app.enforce_timing_lock(0.0);
        assert_eq!(
            app.project.transport.bpm, locked_bpm,
            "the finalizing take still defines the timeline"
        );

        wait_for_recording(&mut app);
        assert!(app.recording.timing_lock.is_none());
        app.project.transport.bpm = locked_bpm / 2.0;
        app.enforce_timing_lock(1.0);
        assert_eq!(
            app.project.transport.bpm,
            locked_bpm / 2.0,
            "the lock is released after finalization"
        );
    }

    #[test]
    fn secondary_take_is_an_edit_even_when_primary_cannot_land() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let primary = app.project.tracks[0].id;
        let secondary = app.project.add_track("Extra").unwrap();
        let take = || AudioTake {
            samples: vec![0.25; 9600],
            started: true,
            sample_rate: 48_000,
            ..Default::default()
        };
        let mut session = midi_recording_session(primary);
        session.audio = Some(take());
        app.recording.session = Some(session);
        app.recording.extra_audio = vec![(secondary, take())];
        app.finish_recording_as_edit(0.0);
        // Simulate the primary destination disappearing before placement.
        assert!(app.project.delete_track(primary));
        app.saved_project = Some(app.project.clone());
        app.is_dirty = false;
        let before = app.history.undo_len();
        wait_for_recording(&mut app);
        assert_eq!(app.recording.unsaved_takes.len(), 1);
        assert_eq!(app.recording.unsaved_takes[0].track_id, primary);
        assert_eq!(app.project.track(secondary).unwrap().audio_clips.len(), 1);
        assert!(app.is_dirty);
        assert_eq!(app.history.undo_len(), before + 1);
    }

    #[test]
    fn multi_track_failed_takes_are_all_parked_and_recoverable() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let extra_id = app.project.add_track("Extra").unwrap();
        let dir =
            std::env::temp_dir().join(format!("overdaw-multi-parked-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Blocked recordings dir (parent is a regular file): every take
        // write fails, as in failed_take_is_parked_and_retry_commits_it.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        app.current_project_path = Some(blocker.join("Song.overdaw.json"));
        let take = |v: f32| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![v; 48_000 * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(take(0.25)),
        });
        app.recording.extra_audio = vec![(extra_id, take(0.5))];

        assert!(!app.finish_recording(0.0, true), "stop queues both tracks");
        wait_for_recording(&mut app);
        assert_eq!(
            app.recording.unsaved_takes.len(),
            2,
            "primary and extra failed takes are both parked, not dropped"
        );
        assert_eq!(app.recording.unsaved_takes[0].track_id, track_id);
        assert_eq!(app.recording.unsaved_takes[1].track_id, extra_id);

        // Retry into a writable folder: both parked takes land as clips.
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        assert!(app.retry_unsaved_take(0.0), "both parked takes recover");
        assert!(app.recording.unsaved_takes.is_empty());
        assert_eq!(app.project.track(track_id).unwrap().audio_clips.len(), 1);
        assert_eq!(app.project.track(extra_id).unwrap().audio_clips.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_adopts_the_finished_journal_by_moving_it() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples: Vec<f32> = (0..48_000 * 2)
            .map(|i| (i as f32 * 0.001).sin() * 0.25)
            .collect();
        let journal = dir.path().join("journal.wav");
        daw_engine::write_recording_wav(&journal, 48_000, &samples).unwrap();

        let result = app.commit_audio_take(
            track_id,
            0,
            &samples,
            48_000,
            0,
            None,
            false,
            &[],
            None,
            Some(&journal),
            0.0,
        );
        assert!(result.is_ok());
        assert!(!journal.exists(), "the journal was moved, not copied");
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let adopted = std::path::Path::new(&clip.file_path);
        assert!(adopted.exists());
        assert_ne!(
            adopted,
            journal.as_path(),
            "the take now lives in project recordings"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_falls_back_to_encoding_when_the_journal_is_missing() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples = vec![0.25_f32; 4_800 * 2];
        let missing = dir.path().join("vanished-journal.wav");
        let result = app.commit_audio_take(
            track_id,
            0,
            &samples,
            48_000,
            0,
            None,
            false,
            &[],
            None,
            Some(&missing),
            0.0,
        );
        assert!(result.is_ok());
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        assert!(
            std::path::Path::new(&clip.file_path).exists(),
            "the fallback wrote a real file"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parked_take_on_disk_pins_no_ram_and_lands_on_retry() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        let samples = vec![0.2_f32; 9_600 * 2];
        let path = dir.path().join("parked.wav");
        daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
        let take = UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::File {
                path: path.clone(),
                offset_ms: 0.0,
            },
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        };
        assert_eq!(take.source.resident_bytes(), 0);
        assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
        assert!(!path.exists(), "retry adopted the file");
        let clips = &app.project.track(track_id).unwrap().audio_clips;
        assert_eq!(clips.len(), 1);
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clips[0].file_path))
            .expect("the adopted take is playable");
        assert_eq!(cached.left_slice().len(), 9_600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parked_file_applies_the_record_offset_when_read_back() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        // 0.5 s at 48 kHz; a 10 ms record offset drops 480 frames.
        let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32).collect();
        let path = dir.path().join("parked-offset.wav");
        daw_engine::write_recording_wav(&path, 48_000, &samples).unwrap();
        let take = UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::File {
                path,
                offset_ms: 10.0,
            },
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        };
        assert!(app.try_commit_parked_take(take, None, false, 0.0).is_ok());
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .expect("the adopted take is playable");
        assert_eq!(cached.left_slice().len(), 24_000 - 480);
        assert_eq!(
            cached.left_slice()[0],
            960.0,
            "the first 480 stereo frames are gone"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_commit_parks_the_journal_file_not_the_take_buffer() {
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        let samples = vec![0.3_f32; 4_800 * 2];
        let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
        let mut take = AudioTake {
            samples: samples.clone(),
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            journal: Some(journal),
            journal_error: None,
            ..Default::default()
        };
        // Simulate capture: the pending tail drains into the journal.
        take.sync_journal();
        // A track id that no longer exists makes placement fail before any
        // new WAV is written.
        app.start_recording_finalization(
            vec![StoppedTake {
                track_id: 999_999,
                audio: take,
                pass_frames: Vec::new(),
                destination: None,
            }],
            FinalizeSettings {
                start_tick: 0,
                offset_ms: 0.0,
                loop_span: None,
                input_counters: None,
                project_path: None,
            },
            0.0,
        );
        wait_for_recording(&mut app);
        assert_eq!(app.recording.unsaved_takes.len(), 1);
        let parked = &app.recording.unsaved_takes[0];
        assert_eq!(
            parked.source.resident_bytes(),
            0,
            "the take waits on disk, not in RAM"
        );
        let ParkedSamples::File { path, .. } = &parked.source else {
            panic!("a finished journal is parked as its file");
        };
        assert!(path.exists());
        assert_eq!(read_parked_take(path).unwrap(), samples);
        let path = path.clone();
        app.discard_unsaved_takes();
        assert!(!path.exists(), "explicit discard removes the parked file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journaled_clicks_keep_frame_positions_across_first_drain_and_reload() {
        for (block, offset_ms, shift) in
            [(64_usize, 0.0, 0_isize), (128, 1.0, -48), (256, -1.0, 48)]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clicks.overdaw.json");
            let (mut app, id) = midi_test_app();
            app.current_project_path = Some(path.clone());
            app.recording.offset_ms = offset_ms;
            let mut take = AudioTake {
                sample_rate: 48_000,
                journal: Some(TakeJournal::start(dir.path(), "Clicks", 48_000).unwrap()),
                ..Default::default()
            };
            // The first drain contains 16 pre-roll frames, then one full block.
            let mut input = vec![0.0; (16 + 4096) * 2];
            input[..32].fill(0.75);
            for (frame, value) in [(block - 1, 0.25), (block, 0.5), (block + 1, 1.0)] {
                input[(16 + frame) * 2] = value;
                input[(16 + frame) * 2 + 1] = -value;
            }
            set_midi_clock(&mut app, 0);
            let t = app.latest_telemetry.as_mut().unwrap();
            t.block_frames = block as u32;
            t.playhead_sample = 2 * block as u64;
            let elapsed = capture_elapsed_frames(
                t,
                t.published_at_ns,
                &app.project.tempo_map(),
                0,
                take.sample_rate,
            );
            take.append_first_drain(&input[..32 + block * 2], elapsed);
            for chunk in input[32 + block * 2..].chunks(block * 2) {
                take.append_interleaved(chunk);
                assert_eq!(take.sync_journal(), None);
            }
            app.recording.session.as_mut().unwrap().audio = Some(take);
            assert!(!app.finish_recording(0.0, true));
            wait_for_recording(&mut app);
            app.project.save_to_file(&path).unwrap();
            let project = Project::load_from_file(&path).unwrap();
            let clip = &project.track(id).unwrap().audio_clips[0];
            assert_eq!(clip.start_tick, 0);
            let samples = read_parked_take(&dir.path().join(&clip.file_path)).unwrap();
            let mut expected = vec![0.0; 4096_usize.checked_add_signed(shift).unwrap() * 2];
            let center = block.checked_add_signed(shift).unwrap() * 2;
            expected[center - 2..center + 4].copy_from_slice(&[0.25, -0.25, 0.5, -0.5, 1.0, -1.0]);
            assert_eq!(
                samples.len(),
                expected.len(),
                "block {block}, offset {offset_ms}"
            );
            assert_eq!(
                samples.iter().zip(expected).position(|(a, b)| *a != b),
                None,
                "first mismatched sample, block {block}, offset {offset_ms}"
            );
        }
    }

    #[test]
    fn journaled_take_with_offset_publishes_via_splice() {
        // Streaming finalize: the journal holds the capture, a positive
        // record offset forces the splice path (not move-adoption), and
        // the landed clip starts after the dropped frames.
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
        let track_id = app.project.tracks[0].id;
        // Realistic levels: publication decodes the published WAV through
        // the standard decoder (which sanitizes to ±16, exactly as a
        // reopened project would), so fixture values stay in range.
        let samples: Vec<f32> = (0..24_000 * 2).map(|i| i as f32 * 0.001).collect();
        let journal = TakeJournal::start(dir.path(), "Take", 48_000).unwrap();
        let mut take = AudioTake {
            samples: samples.clone(),
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            journal: Some(journal),
            journal_error: None,
            ..Default::default()
        };
        take.sync_journal(); // pending tail drains into the journal
        let destination = app.recording_destination(track_id).unwrap();
        app.start_recording_finalization(
            vec![StoppedTake {
                track_id,
                audio: take,
                pass_frames: Vec::new(),
                destination: Some(destination),
            }],
            FinalizeSettings {
                start_tick: 0,
                offset_ms: 10.0,
                loop_span: None,
                input_counters: None,
                project_path: app.current_project_path.clone(),
            },
            0.0,
        );
        wait_for_recording(&mut app);
        assert!(
            app.recording.unsaved_takes.is_empty(),
            "take landed, not parked: {:?}; statuses: {:?}",
            app.recording
                .unsaved_takes
                .iter()
                .map(|t| t.track_id)
                .collect::<Vec<_>>(),
            app.status_messages_for_test()
        );
        let clip = &app.project.track(track_id).unwrap().audio_clips[0];
        let cached = app
            .audio_cache
            .get_cached(std::path::Path::new(&clip.file_path))
            .expect("the spliced take is playable");
        assert_eq!(cached.left_slice().len(), 24_000 - 480);
        assert!(
            (cached.left_slice()[0] - 0.96).abs() < 1e-6,
            "10 ms offset spliced off the front, got {}",
            cached.left_slice()[0]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_take_to_missing_track_writes_no_orphan_wav() {
        // The recording guards only check the primary session track, so
        // an extra_audio track can be deleted/frozen mid-take. The commit
        // must then fail before writing any WAV (the caller parks the
        // samples in memory for Retry), never orphaning files that each
        // retry would rewrite.
        let mut app = DawApp::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("take.wav");
        let result = app.commit_audio_take(
            999_999,
            0,
            &[0.25; 200],
            48_000,
            0,
            Some(&path),
            false,
            &[],
            None,
            None,
            0.0,
        );
        assert!(result.is_err(), "missing target track rejects the commit");
        assert!(
            !path.exists(),
            "no WAV may be written when the take cannot be placed"
        );
    }

    #[test]
    fn punch_out_stop_lands_take_as_one_undoable_edit() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let dir = std::env::temp_dir().join(format!("overdaw-punch-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.current_project_path = Some(dir.join("Song.overdaw.json"));
        // No live input device in tests: pre-seed the open-failure cache so
        // poll_recording's update_live_input does not try to open one.
        app.recording.input_failure = Some((
            app.recording.input_device.clone(),
            app.selected_host_id,
            None,
        ));
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(AudioTake {
                journal: None,
                journal_error: None,
                samples: vec![0.25; 48_000 * 2],
                started: true,
                sample_rate: 48_000,
                dropped_at_start: 0,
                dropped_seen: 0,
                errors_at_start: 0,
                pass_frames: Vec::new(),
                ..Default::default()
            }),
        });
        app.recording.punch_out_tick = Some(960);
        app.transport.playhead_tick = 960;
        let undo_before = app.history.undo_len();

        let ctx = egui::Context::default();
        app.poll_recording(&ctx, 0.0);
        wait_for_recording(&mut app);

        assert!(
            app.recording.session.is_none(),
            "punch-out stopped the take"
        );
        assert_eq!(
            app.project.track(track_id).unwrap().audio_clips.len(),
            1,
            "take landed"
        );
        assert_eq!(
            app.history.undo_len(),
            undo_before + 1,
            "auto-stopped take is its own undo step"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn midi_overdub_merges_into_existing_clip_as_one_undo_step() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let existing = app.project.add_clip(track_id, "Verse", 0, 3_840).unwrap();
        app.project
            .add_note(track_id, existing, 60, 100, 0, 480)
            .unwrap();
        app.recording.midi_overdub = true;
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: vec![MidiNote {
                    id: 0,
                    pitch: 38,
                    velocity: 100,
                    start_tick: 960,
                    duration_ticks: 240,
                }],
                control_events: vec![MidiControlPoint {
                    id: 0,
                    tick: 480,
                    kind: MidiControlKind::ControlChange(64),
                    value: 127,
                }],
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        app.transport.playhead_tick = 4_800;

        let before = app.project.clone();
        let undo_before = app.history.undo_len();
        assert!(app.finish_recording(0.0, true));
        app.history.record_snapshot(&before);

        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
        let clips = &app.project.track(track_id).unwrap().clips;
        assert_eq!(clips.len(), 1, "no duplicate overlapping clip");
        let clip = &clips[0];
        assert_eq!(clip.id, existing);
        assert_eq!(clip.length_ticks, 7_680, "clip extends past the take end");
        let starts: Vec<_> = clip.notes.iter().map(|n| (n.start_tick, n.pitch)).collect();
        assert_eq!(starts, vec![(0, 60), (960, 38)], "existing note survives");
        assert_eq!(clip.control_events.len(), 1);
        assert_eq!(clip.control_events[0].tick, 480);
        assert_eq!(
            app.selected_clip,
            Some(SelectedClip::Midi(existing)),
            "merged clip stays selected"
        );
    }

    #[test]
    fn loop_recording_captures_one_take_per_pass() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        // Pass 1 at pitch 60, then the playhead wraps back to the loop start.
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        app.transport.playhead_tick = 0;
        app.poll_loop_wraps();
        app.record_note_on(62, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(62, 0);
        app.transport.playhead_tick = 960;

        let before = app.project.clone();
        let undo_before = app.history.undo_len();
        assert!(app.finish_recording(0.0, true));
        app.history.record_snapshot(&before);
        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");

        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| clip.takes.len() == 2)
            .expect("loop recording produced a two-take clip");
        assert_eq!(recorded.start_tick, 0);
        assert_eq!(recorded.length_ticks, 3_840);
        assert_eq!(recorded.takes[0].notes.len(), 1);
        assert_eq!(
            (
                recorded.takes[0].notes[0].start_tick,
                recorded.takes[0].notes[0].pitch
            ),
            (0, 60)
        );
        assert_eq!(recorded.takes[1].notes.len(), 1);
        assert_eq!(
            (
                recorded.takes[1].notes[0].start_tick,
                recorded.takes[1].notes[0].pitch
            ),
            (0, 62)
        );
        assert_eq!(recorded.active_take, 1, "latest completed pass is active");
        // The clip mirrors the active take.
        assert_eq!(recorded.notes.len(), 1);
        assert_eq!(recorded.notes[0].pitch, 62);
    }

    #[test]
    fn escape_cancels_count_in_unless_a_dialog_owns_escape() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let escape = |app: &mut DawApp, ctx: &egui::Context| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 480.0),
                    )),
                    events: vec![egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
            );
            output.textures_delta.clear();
        };
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let count_in = || RecordSession {
            track_id,
            phase: RecordPhase::CountIn {
                started_at: 0.0,
                total_beats: 4,
                start_tick: 0,
                seen_stopped: false,
            },
            audio: None,
        };

        app.recording.session = Some(count_in());
        escape(&mut app, &ctx);
        assert!(
            app.recording.session.is_none(),
            "Escape cancelled the count-in"
        );

        // With the shortcuts window open, Escape belongs to the dialog: the
        // count-in is left alone (the window closes on the same keypress).
        app.recording.session = Some(count_in());
        app.show_shortcuts = true;
        escape(&mut app, &egui::Context::default());
        assert!(!app.show_shortcuts);
        assert!(
            app.recording.session.is_some(),
            "dialog-owned Escape leaves the count-in alone"
        );
    }

    #[test]
    fn midi_timestamps_map_to_the_heard_tick_between_frames() {
        let telemetry = SharedTelemetry::new(48_000, 120.0, false);
        let mut t = telemetry.read_and_reset_peaks();
        t.playing = true;
        t.bpm = 120.0;
        t.sample_rate = 48_000;
        t.playhead_sample = 96_000; // bar 2 at 120 BPM (one beat = 24_000 frames)
        t.published_at_ns = 1_000_000_000;
        t.block_frames = 480;
        // 0.25 s after publishing = +12_000 frames; minus the 480-frame block being rendered.
        let tempo = TempoMap::constant(t.bpm);
        let tick = heard_tick(&t, 1_250_000_000, &tempo).unwrap();
        let expected = daw_core::sample_to_tick(96_000 + 12_000 - 480, 120.0, 48_000);
        assert_eq!(tick, expected);
        // Events stamped before the publish (common: MIDI arrives mid-frame) still map backwards.
        assert!(heard_tick(&t, 990_000_000, &tempo).unwrap() < tick);
        // Plug-in latency delays what is heard by the same amount.
        t.output_latency_frames = 1_000;
        assert_eq!(
            heard_tick(&t, 1_250_000_000, &tempo).unwrap(),
            daw_core::sample_to_tick(96_000 + 12_000 - 480 - 1_000, 120.0, 48_000)
        );
        t.playing = false;
        assert_eq!(heard_tick(&t, 1_250_000_000, &tempo), None);
    }

    #[test]
    fn clean_project_action_is_guarded_by_a_parked_take() {
        // Regression test (audit test #7 / still-open #1): even on a clean
        // (non-dirty) project, a parked take must route New/Close through
        // the pending-action guard instead of being silently discarded.
        let mut app = DawApp::new();
        assert!(!app.is_dirty);
        app.project.name = "Keep Me".to_owned();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        app.request_project_action(crate::project_files::ProjectAction::New, 0.0);
        assert_eq!(app.project.name, "Keep Me", "project must not be replaced");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
        assert!(!app.recording.unsaved_takes.is_empty(), "take must survive");

        app.files.pending_action = None;
        app.request_project_action(crate::project_files::ProjectAction::Close, 0.1);
        assert!(!app.files.closing, "close must wait for the guard");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::Close)
        ));
    }

    fn midi_recording_session(track_id: u64) -> RecordSession {
        RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: vec![MidiNote {
                    id: 0,
                    pitch: 60,
                    velocity: 100,
                    start_tick: 0,
                    duration_ticks: 480,
                }],
                control_events: Vec::new(),
                loop_len_ticks: 0,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        }
    }

    fn midi_test_app() -> (DawApp, u64) {
        let mut app = DawApp::new();
        app.project.transport.bpm = 120.0;
        app.recording.midi_overdub = false;
        app.midi.host = None; // Test fixtures use enabled-list slots without opening hardware.
        let id = app.project.tracks[0].id;
        let mut session = midi_recording_session(id);
        if let RecordPhase::Recording { notes, .. } = &mut session.phase {
            notes.clear();
        }
        app.recording.session = Some(session);
        (app, id)
    }

    fn tagged(port_index: u8, channel: u8, event: LiveMidiEvent) -> TaggedMidiEvent {
        TaggedMidiEvent {
            port_index,
            channel,
            event,
        }
    }

    fn set_midi_clock(app: &mut DawApp, tick: u64) {
        let mut t = SharedTelemetry::new(48_000, 120.0, false).read_and_reset_peaks();
        t.playing = true;
        t.published_at_ns = 1_000_000_000;
        t.block_frames = 0;
        t.playhead_sample = app.project.tempo_map().tick_to_sample(tick, t.sample_rate);
        app.latest_telemetry = Some(t);
        app.transport.playhead_tick = tick;
    }

    #[test]
    fn learned_record_stop_commits_the_preceding_midi_and_guards_new() {
        let (mut app, id) = midi_test_app();
        let stop = tagged(0, 0, LiveMidiEvent::ControlChange { cc: 24, value: 127 });
        app.midi_learn_mode = true;
        app.arm_midi_learn(daw_core::MidiLearnTarget::TransportRecord, 0.0);
        assert!(app.handle_midi_learn(&stop, 0.0));
        app.midi_learn_mode = false;
        app.history.clear();
        app.saved_project = Some(app.project.clone());
        app.update_dirty_state();
        assert!(!app.is_dirty);
        let note = tagged(
            0,
            0,
            LiveMidiEvent::NoteOn {
                pitch: 55,
                velocity: 101,
            },
        );
        app.process_recording_batch(&mut [(note, 100), (stop, 150)], 1.0);
        assert!(app.recording.session.is_none());
        assert_eq!(app.history.undo_len(), 1);
        assert!(app.is_dirty);
        assert_eq!(app.project.track(id).unwrap().clips[0].notes[0].pitch, 55);
        app.request_project_action(crate::project_files::ProjectAction::New, 2.0);
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
        assert!(
            app.history
                .undo(&app.project)
                .unwrap()
                .track(id)
                .unwrap()
                .clips
                .is_empty()
        );
    }

    #[test]
    fn overdub_keeps_early_events_and_the_original_clip_through_reload() {
        for early_note in [true, false] {
            let (mut app, id) = midi_test_app();
            let old_id = app.project.add_clip(id, "Verse", 960, 1_920).unwrap();
            app.project.add_note(id, old_id, 55, 100, 120, 60).unwrap();
            let old = app.project.clip(id, old_id).unwrap().clone();
            app.recording.midi_overdub = true;
            if early_note {
                app.transport.playhead_tick = 240;
                app.record_note_on(60, 90, 0);
                app.transport.playhead_tick = 360;
                app.record_note_off(60, 0);
            }
            app.record_midi_event(
                MidiSource::Local,
                LiveMidiEvent::ControlChange { cc: 64, value: 127 },
                480,
            );
            app.record_midi_event(MidiSource::Local, LiveMidiEvent::PitchBend(-512), 600);
            app.transport.playhead_tick = 1_200;
            app.record_note_on(62, 90, 0);
            app.transport.playhead_tick = 1_320;
            app.record_note_off(62, 0);
            assert!(app.finish_recording_as_edit(1.0));
            let loaded = Project::from_json(&app.project.to_json_pretty().unwrap()).unwrap();
            assert_eq!(loaded.clip(id, old_id).unwrap(), &old);
            let take = loaded
                .track(id)
                .unwrap()
                .clips
                .iter()
                .find(|c| c.id != old_id)
                .unwrap();
            assert_eq!(take.start_tick, 0);
            let expected = if early_note {
                vec![240, 1200]
            } else {
                vec![1200]
            };
            assert_eq!(
                take.notes.iter().map(|n| n.start_tick).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                take.control_events
                    .iter()
                    .map(|p| (p.tick, p.kind, p.value))
                    .collect::<Vec<_>>(),
                vec![
                    (480, MidiControlKind::ControlChange(64), 127),
                    (600, MidiControlKind::PitchBend, -512)
                ]
            );
            let undone = app.history.undo(&app.project).unwrap();
            assert_eq!(undone.track(id).unwrap().clips, vec![old]);
        }
    }

    #[test]
    fn monitor_off_still_records_only_the_session_port_and_channel() {
        let (mut app, id) = midi_test_app();
        app.midi.enabled_ports = vec!["Other".into(), "Keys".into()];
        let track = app.project.track_mut(id).unwrap();
        track.armed = true;
        track.monitor_input = false;
        track.midi_input_port = Some("Keys".into());
        track.midi_input_channel = Some(2);
        assert!(!monitors_live_midi(track));
        let on = LiveMidiEvent::NoteOn {
            pitch: 64,
            velocity: 100,
        };
        let off = LiveMidiEvent::NoteOff { pitch: 64 };
        let cc = LiveMidiEvent::ControlChange { cc: 1, value: 31 };
        let mut events = vec![(tagged(1, 2, on), 500_000_000)];
        for (port, channel) in [(0, 2), (1, 0)] {
            for event in [
                on,
                off,
                cc,
                LiveMidiEvent::PitchBend(321),
                LiveMidiEvent::AllNotesOff,
            ] {
                events.push((tagged(port, channel, event), 600_000_000));
            }
        }
        events.push((tagged(1, 2, off), 750_000_000));
        set_midi_clock(&mut app, 960);
        app.process_recording_batch(&mut events, 0.1);
        assert!(app.finish_recording_as_edit(0.2));
        let clip = &app.project.track(id).unwrap().clips[0];
        assert_eq!(clip.notes.len(), 1);
        assert_eq!(clip.notes[0].duration_ticks, 480);
        assert!(clip.control_events.is_empty());
        app.project.track_mut(id).unwrap().monitor_input = true;
        assert!(monitors_live_midi(app.project.track(id).unwrap()));
    }

    #[test]
    fn omni_recording_merges_by_timestamp_and_keeps_same_pitch_owners() {
        let (mut app, id) = midi_test_app();
        let on = LiveMidiEvent::NoteOn {
            pitch: 60,
            velocity: 90,
        };
        let cc = |value| LiveMidiEvent::ControlChange { cc: 7, value };
        set_midi_clock(&mut app, 960);
        // Port queues drain separately. The later CC must win on a shared tick.
        app.process_recording_batch(
            &mut [
                (tagged(0, 0, on), 500_000_000),
                (tagged(0, 0, cc(60)), 625_100_000),
                (
                    tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                    1_000_000_000,
                ),
                (tagged(1, 0, on), 562_500_000),
                (tagged(1, 0, cc(20)), 625_000_000),
                (tagged(1, 0, LiveMidiEvent::AllNotesOff), 750_000_000),
            ],
            0.1,
        );
        assert!(app.finish_recording_as_edit(0.2));
        let clip = &app.project.track(id).unwrap().clips[0];
        let mut notes = clip
            .notes
            .iter()
            .map(|n| (n.start_tick, n.duration_ticks))
            .collect::<Vec<_>>();
        notes.sort_unstable();
        assert_eq!(notes, [(0, 960), (120, 360)]);
        assert_eq!(clip.control_events[0].value, 60);
    }

    #[test]
    fn punch_and_audio_start_use_the_same_rounded_frame_at_44100_hz() {
        let (mut app, _) = midi_test_app();
        // At 120 BPM tick 977 is at 22,440.46875 frames, rendered at 22,440.
        let tempo = app.project.tempo_map();
        app.recording.punch_out_tick = Some(977);
        set_midi_clock(&mut app, 977);
        let t = app.latest_telemetry.as_mut().unwrap();
        t.sample_rate = 44_100;
        t.block_frames = 128;
        t.output_latency_frames = 37;
        t.playhead_sample = 22_440 + 128 + 37;
        let at = t.published_at_ns;
        assert_eq!(capture_elapsed_frames(t, at, &tempo, 977, 48_000), 0);
        assert_eq!(
            capture_elapsed_frames(t, at + 10_000_000, &tempo, 977, 48_000),
            480
        );
        assert_eq!(app.hardware_midi_tick(at - 22_676, &tempo, 0, 0), 976);
        assert_eq!(app.hardware_midi_tick(at, &tempo, 0, 0), 977);
    }

    #[test]
    fn midi_punch_boundary_survives_block_timing_and_project_reload() {
        // At 120 BPM and 48 kHz each tick spans 25 samples. The punch
        // ends at frame 24,000, exactly one block after the clock anchor.
        for block in [64_u32, 128, 256] {
            for latency in [0, 37] {
                let (mut app, id) = midi_test_app();
                app.recording.punch_out_tick = Some(960);
                set_midi_clock(&mut app, 960);
                let t = app.latest_telemetry.as_mut().unwrap();
                t.block_frames = block;
                t.output_latency_frames = latency;
                t.playhead_sample = 24_000 + u64::from(latency);
                let stamp = |delta: i64| {
                    (1_000_000_000
                        + ((i64::from(block) + delta) as f64 * 1e9 / 48_000.0).round() as i64)
                        as u64
                };
                let on = |pitch| {
                    tagged(
                        0,
                        0,
                        LiveMidiEvent::NoteOn {
                            pitch,
                            velocity: 90,
                        },
                    )
                };
                app.process_recording_batch(
                    &mut [
                        (on(60), stamp(-2400)),
                        (
                            tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                            stamp(-600),
                        ),
                        (on(61), stamp(-1)),
                        (on(62), stamp(0)),
                        (on(63), stamp(1)),
                    ],
                    0.1,
                );
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("timing.overdaw.json");
                app.project.save_to_file(&path).unwrap();
                let project = daw_core::Project::load_from_file(&path).unwrap();
                let notes = &project.track(id).unwrap().clips[0].notes;
                let positions: Vec<_> = notes
                    .iter()
                    .map(|n| (n.pitch, n.start_tick, n.duration_ticks))
                    .collect();
                assert_eq!(
                    positions,
                    [(60, 864, 72), (61, 959, 1)],
                    "block {block}, latency {latency}"
                );
            }
        }
    }

    #[test]
    fn punch_out_keeps_only_events_before_the_boundary_including_a_wrap() {
        for wrapped in [false, true] {
            let (mut app, id) = midi_test_app();
            let end = 3_840;
            app.recording.punch_out_tick = Some(end);
            if wrapped {
                app.project.transport.loop_region =
                    daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
                if let RecordPhase::Recording {
                    loop_len_ticks,
                    last_raw_tick,
                    ..
                } = &mut app.recording.session.as_mut().unwrap().phase
                {
                    *loop_len_ticks = end;
                    *last_raw_tick = end - 120;
                }
            }
            set_midi_clock(&mut app, if wrapped { 48 } else { end + 48 });
            let on = |pitch| {
                tagged(
                    0,
                    0,
                    LiveMidiEvent::NoteOn {
                        pitch,
                        velocity: 100,
                    },
                )
            };
            let cc = |value| tagged(0, 0, LiveMidiEvent::ControlChange { cc: 7, value });
            app.process_recording_batch(
                &mut [
                    (on(60), 900_000_000),
                    (
                        tagged(0, 0, LiveMidiEvent::NoteOff { pitch: 60 }),
                        950_000_000,
                    ),
                    (on(62), 962_500_000),
                    (cc(64), 962_500_000),
                    (tagged(0, 0, LiveMidiEvent::PitchBend(-50)), 974_900_000),
                    (cc(65), 975_000_000),
                    (on(64), 1_000_000_000),
                ],
                0.1,
            );
            assert!(app.recording.session.is_none());
            assert_eq!(app.history.undo_len(), 1);
            let clip = &app.project.track(id).unwrap().clips[0];
            assert_eq!(clip.notes.len(), 2);
            assert_eq!(clip.notes[0].duration_ticks, 96);
            assert_eq!(clip.notes[1].pitch, 62);
            assert_eq!(clip.notes[1].start_tick, end - 24);
            assert_eq!(clip.notes[1].duration_ticks, 24);
            assert_eq!(clip.control_events.len(), 2);
            assert_eq!(clip.control_events[0].value, 64);
            assert_eq!(clip.control_events[1].tick, end - 1);
            assert_eq!(clip.control_events[1].value, -50);
            assert_eq!(clip.takes.len(), usize::from(wrapped));
        }
    }

    #[test]
    fn guard_save_commits_the_active_take_before_replacing_the_project() {
        let path = std::env::temp_dir().join(format!(
            "overdaw-guard-save-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut app = DawApp::new();
        app.current_project_path = Some(path.clone());
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(app.recording.session.is_none(), "session resolved");
        let saved = daw_core::Project::load_from_file(&path).unwrap();
        let track = saved
            .tracks
            .iter()
            .find(|t| t.id == track_id)
            .expect("recorded track in saved project");
        assert!(
            track
                .clips
                .iter()
                .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
            "saved project contains the committed take"
        );
        assert_eq!(app.project.name, "Untitled", "New applied after the save");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn guard_discard_changes_ends_the_active_recording_without_a_clip() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Discard Changes", 0.0);

        assert!(app.recording.session.is_none(), "session ended cleanly");
        assert_eq!(app.project.name, "Untitled", "New applied");
        assert!(
            app.project.tracks.iter().all(|t| t.clips.is_empty()),
            "discarded take left no clip behind"
        );
    }

    #[test]
    fn guard_discard_take_only_does_not_apply_the_action_during_recording() {
        let mut app = DawApp::new();
        app.project.name = "Keep Me".to_owned();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Discard Take Only", 0.0);

        assert!(
            app.recording.unsaved_takes.is_empty(),
            "parked take discarded"
        );
        assert!(
            app.recording.session.is_some(),
            "active recording untouched"
        );
        assert_eq!(app.project.name, "Keep Me", "action must not apply yet");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
    }

    #[test]
    fn start_recording_refuses_while_a_take_is_parked() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        app.start_recording(0.0);

        assert!(app.recording.session.is_none(), "recording must not start");
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "parked take survives the refused start"
        );
    }

    #[test]
    fn undo_redo_and_history_jump_are_guarded_during_recording() {
        let mut app = DawApp::new();
        let before = app.project.clone();
        app.project.name = "Edited".to_owned();
        app.history.record_snapshot(&before);
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));

        app.perform_undo(0.0);
        assert_eq!(app.project.name, "Edited", "undo must not fire mid-take");
        app.jump_history(-1, 0.0);
        assert_eq!(app.project.name, "Edited", "history jump must not fire");
        app.perform_redo(0.0);
        assert_eq!(app.project.name, "Edited", "redo must not fire mid-take");
        assert!(
            app.recording.session.is_some(),
            "session survives the refused history operations"
        );

        // Same guard while the take is finalizing (session already gone,
        // completion worker still in flight).
        app.recording.session = None;
        let (_tx, finished) = std::sync::mpsc::channel();
        app.recording.finalization = Some(RecordingFinalization {
            generation: app.project_generation,
            finished,
        });
        app.perform_undo(0.0);
        assert_eq!(
            app.project.name, "Edited",
            "undo must not fire mid-finalization"
        );
        app.jump_history(-1, 0.0);
        assert_eq!(app.project.name, "Edited", "history jump must not fire");
        app.perform_redo(0.0);
        assert_eq!(
            app.project.name, "Edited",
            "redo must not fire mid-finalization"
        );
        assert!(
            app.recording.is_finalizing(),
            "finalization survives the refused history operations"
        );
    }

    #[test]
    fn guard_save_with_parked_take_routes_to_save_take_as() {
        let mut app = DawApp::new();
        app.project.name = "Keep Me".to_owned();
        app.current_project_path = Some(std::path::PathBuf::from("song.json"));
        let track_id = app.project.tracks[0].id;
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.0, 0.0]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(
            matches!(
                app.files.picker,
                Some(crate::project_files::FilePicker::SaveTakeAs)
            ),
            "parked take must be saved explicitly before replacing"
        );
        assert_eq!(app.project.name, "Keep Me", "project not replaced yet");
        assert!(!app.recording.unsaved_takes.is_empty(), "take not dropped");
        assert!(matches!(
            app.files.pending_action,
            Some(crate::project_files::ProjectAction::New)
        ));
    }

    #[test]
    fn save_take_as_refuses_project_media_and_keeps_take_parked() {
        let dir = std::env::temp_dir().join(format!(
            "overdaw-save-take-as-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("referenced.wav");
        let other = dir.join("other.wav");
        std::fs::write(&sentinel, b"keep me").unwrap();
        std::fs::write(&other, b"other").unwrap();

        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let clip_id = app
            .project
            .add_audio_clip(track_id, "Take", other.to_string_lossy(), 0, 960)
            .unwrap();
        {
            let clip = app.project.audio_clip_mut(track_id, clip_id).unwrap();
            clip.takes = vec![
                daw_core::AudioTake {
                    name: "Take 1".to_owned(),
                    file_path: other.to_string_lossy().into_owned(),
                    offset_secs: 0.0,
                },
                daw_core::AudioTake {
                    name: "Take 2".to_owned(),
                    file_path: sentinel.to_string_lossy().into_owned(),
                    offset_secs: 0.0,
                },
            ];
            clip.active_take = 0;
        }
        app.recording.unsaved_takes = vec![UnsavedTake {
            track_id,
            start_tick: 0,
            source: ParkedSamples::Memory(vec![0.25; 4_800 * 2]),
            recovery: None,
            sample_rate: 48_000,
            dropped: 0,
            take_offsets: Vec::new(),
            loop_span: None,
        }];

        assert!(!app.commit_unsaved_take_to(&sentinel, true, 0.0));
        assert_eq!(
            std::fs::read(&sentinel).unwrap(),
            b"keep me",
            "referenced media must survive"
        );
        assert!(
            !app.recording.unsaved_takes.is_empty(),
            "take stays parked and retryable"
        );

        let safe = dir.join("parked.wav");
        assert!(app.commit_unsaved_take_to(&safe, false, 0.0));
        assert!(app.recording.unsaved_takes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_target_rejects_group_and_return_tracks() {
        let mut app = DawApp::new();
        let group = app.project.add_group_track("Bus").unwrap();
        let instrument = app.project.tracks[0].id;
        for track in &mut app.project.tracks {
            track.armed = false;
        }
        assert_eq!(
            recording_target(&app.project, Some(group)),
            Err("Group and return tracks can't record: select an instrument track")
        );
        assert_eq!(
            recording_target(&app.project, Some(instrument)),
            Ok(instrument)
        );
        app.project.track_mut(instrument).unwrap().armed = true;
        assert_eq!(recording_target(&app.project, Some(group)), Ok(instrument));
    }

    #[test]
    fn guard_save_without_path_keeps_take_dirty_and_undoable() {
        let mut app = DawApp::new();
        let name_before = app.project.name.clone();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.files.pending_action = Some(crate::project_files::ProjectAction::New);

        app.apply_project_guard_choice("Save", 0.0);

        assert!(app.recording.session.is_none(), "session resolved");
        assert!(app.is_dirty, "committed take must mark the project dirty");
        assert_eq!(app.history.undo_len(), 1, "take commit is one undo step");
        assert_eq!(app.project.name, name_before, "project not replaced yet");
        assert!(
            matches!(
                app.files.picker,
                Some(crate::project_files::FilePicker::SaveProject { .. })
            ),
            "save picker opens for the unsaved project"
        );
        assert!(
            app.project
                .track(track_id)
                .unwrap()
                .clips
                .iter()
                .any(|c| c.notes.iter().any(|n| n.pitch == 60)),
            "take clip is in the project awaiting save"
        );
    }

    #[test]
    fn loop_stop_after_wrap_selects_last_nonempty_pass() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();

        assert!(app.finish_recording(0.0, true));
        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| !clip.takes.is_empty())
            .expect("recorded loop clip");
        assert_eq!(recorded.takes.len(), 1, "no empty trailing take");
        assert_eq!(recorded.active_take, 0, "last non-empty pass is active");
        assert_eq!(recorded.notes.len(), 1);
        assert_eq!(recorded.notes[0].pitch, 60);
    }

    #[test]
    fn loop_take_boundaries_ignore_ui_poll_delay_after_reload() {
        let (mut app, id) = midi_test_app();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("loop.overdaw.json");
        app.current_project_path = Some(path.clone());
        app.project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
        let session = app.recording.session.as_mut().unwrap();
        let RecordPhase::Recording {
            loop_len_ticks,
            last_raw_tick,
            ..
        } = &mut session.phase
        else {
            unreachable!()
        };
        *loop_len_ticks = 3840;
        *last_raw_tick = 3800;
        session.audio = Some(AudioTake {
            sample_rate: 48000,
            started: true,
            samples: vec![0.125; 2 * (96000 + 912)],
            ..Default::default()
        });
        // The UI drained another 19 ms of input before seeing the wrap.
        app.transport.playhead_tick = 36;
        app.poll_loop_wraps();
        assert!(!app.finish_recording(0.0, true));
        wait_for_recording(&mut app);
        app.project.save_to_file(&path).unwrap();
        let reopened = Project::load_from_file(&path).unwrap();
        let takes = &reopened.track(id).unwrap().audio_clips[0].takes;
        assert_eq!(takes.len(), 2, "the tail belongs to a second take");
        assert_eq!(takes[1].offset_secs, 2.0);
    }

    #[test]
    fn compensated_midi_across_wrap_survives_reload_and_export() {
        use daw_engine::clap_host::{BUILTIN_BUNDLE_PATH, ClapPluginRole, LoadedClapPlugin};
        let (mut app, id) = midi_test_app();
        let parallel = app.project.add_track("Lookahead").unwrap();
        let cfg = daw_core::ClapPluginConfig {
            bundle_path: BUILTIN_BUNDLE_PATH.into(),
            plugin_id: "org.overdaw.limiter".into(),
            ..Default::default()
        };
        let role = ClapPluginRole::Effect(0);
        let (_plugin, node) = LoadedClapPlugin::load_from_path(
            Path::new(BUILTIN_BUNDLE_PATH),
            &cfg.plugin_id,
            "",
            role,
            48000,
            daw_engine::MAX_BLOCK_FRAMES,
            None,
        )
        .unwrap();
        app.project
            .track_mut(parallel)
            .unwrap()
            .clap_effects
            .push(cfg);
        app.project.transport.loop_region =
            daw_core::LoopRegion::bars(0, 1, daw_core::TimeSignature::FOUR_FOUR, true);
        let (mut engine, mut io) = daw_engine::AudioEngine::from_project(48000, &app.project);
        io.clap_cmd_tx
            .push(ClapTrackCommand::SetNode {
                track_id: parallel,
                role,
                node: Some(node),
            })
            .unwrap();
        io.cmd_tx
            .push(Command::SeekTick {
                tick: 3600,
                generation: 1,
            })
            .unwrap();
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        // Advance 6,000 frames to the wrap, then 2,448 beyond it.
        for _ in 0..66 {
            engine.render_interleaved_f32(&mut [0.0; 256], 2);
        }
        let mut t = io.telemetry.read_and_reset_peaks();
        assert_eq!((t.playhead_sample, t.output_latency_frames), (2448, 240));
        t.published_at_ns = 1_000_000_000;
        app.transport.playhead_tick = t.playhead_tick;
        app.latest_telemetry = Some(t);
        let RecordPhase::Recording {
            loop_len_ticks,
            last_raw_tick,
            ..
        } = &mut app.recording.session.as_mut().unwrap().phase
        else {
            unreachable!()
        };
        *loop_len_ticks = 3840;
        *last_raw_tick = 3600;
        // First audible frame at callback entry is 2448 - 128 - 240 = 2080.
        let stamp = |frame: i64| {
            (1_000_000_000 + ((frame - 2080) as f64 * 1e9 / 48000.0).round() as i64) as u64
        };
        let on = |pitch| {
            tagged(
                0,
                0,
                LiveMidiEvent::NoteOn {
                    pitch,
                    velocity: 100,
                },
            )
        };
        let off = |pitch| tagged(0, 0, LiveMidiEvent::NoteOff { pitch });
        app.process_recording_batch(
            &mut [
                (on(60), stamp(-2400)),
                (off(60), stamp(-600)),
                (on(62), stamp(250)),
                (off(62), stamp(2050)),
            ],
            0.0,
        );
        app.latest_telemetry = None;
        assert!(app.finish_recording_as_edit(0.1));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.overdaw.json");
        app.project.save_to_file(&path).unwrap();
        let reopened = Project::load_from_file(&path).unwrap();
        let clip = &reopened.track(id).unwrap().clips[0];
        assert_eq!(clip.takes.len(), 2);
        for (take, (pitch, tick)) in clip.takes.iter().zip([(60, 3744), (62, 10)]) {
            assert_eq!(take.notes.len(), 1);
            let n = take.notes[0];
            assert_eq!((n.pitch, n.start_tick, n.duration_ticks), (pitch, tick, 72));
        }
        let wav = dir.path().join("recorded.wav");
        daw_engine::export_project_to_wav(
            &reopened,
            &wav,
            daw_engine::ExportConfig {
                sample_rate: 48000,
                format: daw_engine::WavFormat::Float32,
                range: daw_engine::ExportRange::LoopRegion,
                tail_secs: 0.0,
                dither: false,
                ..Default::default()
            },
        )
        .unwrap();
        let samples = read_parked_take(&wav).unwrap();
        assert_eq!(samples.len(), 96000 * 2);
        assert!(samples[..250 * 2].iter().all(|s| *s == 0.0));
        assert!(samples[250 * 2..500 * 2].iter().any(|s| s.abs() > 0.001));
    }

    #[test]
    fn audio_loop_take_offsets_follow_record_latency() {
        for (offset_ms, expected) in [(500.0, 0.5), (-500.0, 1.5)] {
            let dir = tempfile::tempdir().unwrap();
            let mut app = DawApp::new();
            app.current_project_path = Some(dir.path().join("Song.overdaw.json"));
            app.recording.offset_ms = offset_ms;
            let track_id = app.project.tracks[0].id;
            let sig = app.project.transport.time_signature;
            app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
            app.recording.session = Some(RecordSession {
                track_id,
                phase: RecordPhase::Recording {
                    start_tick: 0,
                    active_notes: HashMap::new(),
                    notes: Vec::new(),
                    control_events: Vec::new(),
                    loop_len_ticks: 3_840,
                    wrap_count: 1,
                    last_raw_tick: 0,
                    prev_playhead_tick: 0,
                    audio_pass_frames: vec![48_000],
                },
                audio: Some(AudioTake {
                    journal: None,
                    journal_error: None,
                    samples: vec![0.1; 96_000 * 2],
                    started: true,
                    sample_rate: 48_000,
                    dropped_at_start: 0,
                    dropped_seen: 0,
                    errors_at_start: 0,
                    pass_frames: Vec::new(),
                    ..Default::default()
                }),
            });

            assert!(!app.finish_recording(0.0, true));
            wait_for_recording(&mut app);
            let clip = &app.project.track(track_id).unwrap().audio_clips[0];
            let offsets: Vec<f64> = clip.takes.iter().map(|take| take.offset_secs).collect();
            assert_eq!(offsets.len(), 2, "latency {offset_ms} ms");
            assert!(
                (offsets[1] - expected).abs() < 1e-9,
                "{offset_ms} ms latency should shift pass 2 to {expected} s, got {offsets:?}"
            );
        }
    }

    #[test]
    fn escape_with_popup_open_leaves_recording_alone() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        // One frame: open a popup (context-menu stand-in), then run the
        // keyboard handler with Escape pressed.
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let resp = ui.button("menu");
                egui::Popup::menu(&resp).open(true).show(|ui| {
                    ui.label("menu");
                });
                assert!(ui.ctx().any_popup_open(), "popup registered open");
                app.handle_keyboard_input(ui.ctx(), 0.0);
                app.focus.end_pass(ui.ctx());
            },
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "first Escape only dismisses the menu"
        );

        // Previous-frame tracking: the real handler runs before menus draw,
        // so a popup tracked from last frame also owns Escape.
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "tracked popup state also owns Escape"
        );
    }
    #[test]
    fn sparse_loop_recording_keeps_pass_indices_across_silent_wrap() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let sig = app.project.transport.time_signature;
        app.project.transport.loop_region = daw_core::LoopRegion::bars(0, 1, sig, true);
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 3_840,
                wrap_count: 0,
                last_raw_tick: 0,
                prev_playhead_tick: 0,
                audio_pass_frames: Vec::new(),
            },
            audio: None,
        });
        // Pass 1: one note.
        app.transport.playhead_tick = 0;
        app.record_note_on(60, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(60, 0);
        // Wrap into pass 2, which stays silent, then wrap into pass 3.
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 3_000;
        app.poll_loop_wraps();
        app.transport.playhead_tick = 100;
        app.poll_loop_wraps();
        app.record_note_on(62, 100, 0);
        app.transport.playhead_tick = 480;
        app.record_note_off(62, 0);

        assert!(app.finish_recording(0.0, true));
        let recorded = app
            .project
            .track(track_id)
            .unwrap()
            .clips
            .iter()
            .find(|clip| !clip.takes.is_empty())
            .expect("recorded loop clip");
        assert_eq!(
            recorded.takes.len(),
            3,
            "silent middle pass kept as empty take"
        );
        assert_eq!(recorded.takes[0].notes[0].pitch, 60);
        assert!(recorded.takes[1].notes.is_empty());
        assert_eq!(recorded.active_take, 2, "last non-empty pass is active");
        assert_eq!(recorded.notes[0].pitch, 62);
        assert_eq!(recorded.notes[0].start_tick, 100);
    }

    #[test]
    fn recording_target_refuses_frozen_return_and_group_arming() {
        let mut app = DawApp::new();
        let group = app.project.add_group_track("Bus").unwrap();
        let ret = app.project.add_return_track("Return").unwrap();
        let frozen_track = app.project.add_track("Frozen").unwrap();
        let clip_id = app
            .project
            .add_audio_clip(frozen_track, "Take", "take.wav", 0, 960)
            .unwrap();
        let rendered = app
            .project
            .audio_clip(frozen_track, clip_id)
            .unwrap()
            .clone();
        app.project.track_mut(frozen_track).unwrap().frozen = Some(rendered);
        for track in &mut app.project.tracks {
            track.armed = false;
        }
        assert_eq!(
            recording_target(&app.project, Some(ret)),
            Err("Group and return tracks can't record: select an instrument track")
        );
        assert_eq!(
            recording_target(&app.project, Some(frozen_track)),
            Err("Unfreeze the track before recording")
        );
        for track_id in [group, ret, frozen_track] {
            set_track_armed(&mut app.project, track_id, true);
            assert!(
                !app.project.track(track_id).unwrap().armed,
                "non-clip-accepting track must never arm"
            );
        }
    }

    #[test]
    fn multiple_tracks_can_stay_armed_and_exclusive_arming_clears_others() {
        let mut app = DawApp::new();
        let first = app.project.tracks[0].id;
        let second = app.project.add_track("Second").unwrap();
        set_track_armed(&mut app.project, first, true);
        set_track_armed(&mut app.project, second, true);
        assert!(app.project.track(first).unwrap().armed);
        assert!(app.project.track(second).unwrap().armed);
        set_track_armed_exclusive(&mut app.project, second, true);
        assert!(!app.project.track(first).unwrap().armed);
        assert!(app.project.track(second).unwrap().armed);
        normalize_armed_tracks(&mut app.project);
        assert!(app.project.track(second).unwrap().armed);
    }

    #[test]
    fn escape_with_clap_editor_open_leaves_recording_alone() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.clap.editor_slot = Some((track_id, daw_engine::clap_host::ClapPluginRole::Instrument));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| app.handle_keyboard_input(ui.ctx(), 0.0),
        );
        output.textures_delta.clear();
        assert!(
            app.recording.session.is_some(),
            "Escape closes the editor window first; the take survives"
        );
        assert!(app.clap.editor_slot.is_none());
    }

    #[test]
    fn input_overflow_is_padded_with_silence_to_keep_the_take_aligned() {
        let mut take = AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.5; 8],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 10,
            dropped_seen: 10,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        take.pad_dropped(10);
        assert_eq!(take.samples.len(), 8, "no drop, no padding");
        take.pad_dropped(13);
        assert_eq!(
            take.samples.len(),
            14,
            "3 dropped frames -> 3 silent frames"
        );
        assert!(take.samples[8..].iter().all(|s| *s == 0.0));
        take.pad_dropped(13);
        assert_eq!(take.samples.len(), 14, "a gap is padded once");
        // A counter jump far beyond any real stall is not padded.
        take.pad_dropped(u64::MAX);
        assert_eq!(take.samples.len(), 14);
    }

    #[test]
    fn loop_and_tempo_stay_locked_while_a_take_records() {
        let mut app = DawApp::new();
        app.project = Project::demo_4bar();
        let track_id = app.project.tracks[0].id;
        app.recording.session = Some(midi_recording_session(track_id));
        app.enforce_timing_lock(0.0);
        let locked = app.recording.timing_lock.clone().expect("lock captured");

        // Engine commands carry the locked values whatever an editor sends.
        let lock = app.recording.timing_lock.as_ref().unwrap();
        assert!(matches!(
            lock.pin(Command::SetLoopEnabled(!locked.loop_region.enabled)),
            Command::SetLoopEnabled(enabled) if enabled == locked.loop_region.enabled
        ));
        assert!(matches!(
            lock.pin(Command::SetLoopRange { start_tick: 1, end_tick: 2 }),
            Command::SetLoopRange { start_tick, end_tick }
                if (start_tick, end_tick)
                    == (locked.loop_region.start_tick, locked.loop_region.end_tick)
        ));
        assert!(
            matches!(lock.pin(Command::SetBpm(61.0)), Command::SetBpm(bpm) if bpm == locked.bpm)
        );

        // An editor moves the loop and changes the tempo mid-take: restored.
        app.project.transport.loop_region.end_tick += 960;
        app.project.transport.loop_region.enabled = !locked.loop_region.enabled;
        app.project.transport.bpm = locked.bpm / 2.0;
        app.enforce_timing_lock(1.0);
        assert_eq!(TimingLock::of(&app.project), locked);

        // Ending the take releases the lock.
        app.recording.session = None;
        app.enforce_timing_lock(2.0);
        assert!(app.recording.timing_lock.is_none());
        app.project.transport.bpm = 90.0;
        app.enforce_timing_lock(3.0);
        assert_eq!(app.project.transport.bpm, 90.0);
    }

    #[test]
    fn finish_drain_demuxes_residual_into_primary_and_extras() {
        // 3 frames of 4-channel input; primary takes pair (0,1), the
        // extra takes pair (2,3). Both must receive the residual tail.
        let raw: Vec<f32> = vec![
            0.0, 10.0, 20.0, 30.0, //
            1.0, 11.0, 21.0, 31.0, //
            2.0, 12.0, 22.0, 32.0,
        ];
        let take = |v: f32| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![v, v],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        let mut primary = take(99.0);
        let mut extra = take(88.0);
        apply_drained_raw(
            &mut primary,
            &raw,
            4,
            daw_engine::InputChannelMap::StereoPair(0),
            0,
            0,
        );
        apply_drained_raw(
            &mut extra,
            &raw,
            4,
            daw_engine::InputChannelMap::StereoPair(2),
            0,
            0,
        );
        assert_eq!(
            primary.samples,
            vec![99.0, 99.0, 0.0, 10.0, 1.0, 11.0, 2.0, 12.0],
            "primary receives its channel pair of the residual"
        );
        assert_eq!(
            extra.samples,
            vec![88.0, 88.0, 20.0, 30.0, 21.0, 31.0, 22.0, 32.0],
            "extra receives its channel pair of the residual (no lost tail)"
        );
    }

    #[test]
    fn poll_loop_wraps_stamps_extra_pass_frames() {
        let mut app = DawApp::new();
        let track_id = app.project.tracks[0].id;
        let extra_id = app.project.add_track("Extra").unwrap();
        app.transport.playhead_tick = 0;
        let take = |frames: usize| AudioTake {
            journal: None,
            journal_error: None,
            samples: vec![0.0; frames * 2],
            started: true,
            sample_rate: 48_000,
            dropped_at_start: 0,
            dropped_seen: 0,
            errors_at_start: 0,
            pass_frames: Vec::new(),
            ..Default::default()
        };
        app.recording.session = Some(RecordSession {
            track_id,
            phase: RecordPhase::Recording {
                start_tick: 0,
                active_notes: HashMap::new(),
                notes: Vec::new(),
                control_events: Vec::new(),
                loop_len_ticks: 1_920,
                wrap_count: 0,
                last_raw_tick: 3_840,
                prev_playhead_tick: 3_840,
                audio_pass_frames: Vec::new(),
            },
            audio: Some(take(4_800)),
        });
        app.recording.extra_audio = vec![(extra_id, take(2_400))];

        app.poll_loop_wraps();

        assert_eq!(
            app.recording.extra_audio[0].1.pass_frames,
            vec![2_400],
            "extra take stamps its own loop-pass frame"
        );
        match &app.recording.session {
            Some(RecordSession {
                phase:
                    RecordPhase::Recording {
                        audio_pass_frames,
                        wrap_count,
                        ..
                    },
                ..
            }) => {
                assert_eq!(*wrap_count, 1);
                assert_eq!(*audio_pass_frames, vec![4_800], "primary pass stamped");
            }
            _ => panic!("recording session with phase list expected"),
        }
    }
}
