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

mod finalize;
mod live_input;
mod poll;
mod retro;
mod session;
mod start_stop;
mod take_io;
mod takes;
use take_io::*;
#[cfg(test)]
pub(crate) mod tests;

/// One recently played MIDI event kept for retrospective capture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetroEvent {
    pub(crate) event: LiveMidiEvent,
    pub(crate) at_ns: u64,
    /// Song tick when played during playback (`None` when stopped).
    pub(crate) song_tick: Option<u64>,
    /// Hardware channel the event arrived on; `None` for local keys.
    pub(crate) channel: Option<u8>,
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
    pub(crate) fn push(
        &mut self,
        event: LiveMidiEvent,
        channel: Option<u8>,
        at_ns: u64,
        song_tick: Option<u64>,
    ) {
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
            channel: channel.map(|channel| channel.min(15)),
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

impl MidiSource {
    /// Explicit MIDI channel to persist with captured events, or `None`
    /// for local keys that should follow the track setting.
    fn channel(self) -> Option<u8> {
        match self {
            Self::Local => None,
            Self::Hardware { channel, .. } => Some(channel.min(15)),
        }
    }
}

enum RecordPhase {
    /// Context playback (or a pending seek) before Punch In. Input is discarded
    /// until the engine acknowledges this pass and reaches the locator.
    PreRoll {
        punch_in_tick: u64,
        punch_out_tick: Option<u64>,
        generation: u64,
    },
    /// The engine plays the count-in clicks and starts playback on the exact frame it ends.
    CountIn {
        started_at: f64,
        total_beats: u32,
        /// Playhead while the engine is stopped for the count-in; recording starts here.
        start_tick: u64,
        /// Guards against stale "playing" telemetry from before the count-in was queued.
        generation: u64,
    },
    Recording {
        start_tick: u64,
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
    /// First audio take, if present, belongs to track_id.
    audio: Option<AudioTake>,
    extra_audio: Vec<(u64, AudioTake)>,
    midi: Vec<MidiRecording>,
}

impl RecordSession {
    pub(crate) fn includes(&self, id: u64) -> bool {
        self.track_id == id
            || self.extra_audio.iter().any(|(tid, _)| *tid == id)
            || self.midi.iter().any(|take| take.track_id == id)
    }

    pub(crate) fn preview_start(&self, id: u64) -> Option<u64> {
        match self.phase {
            RecordPhase::Recording { start_tick, .. } if self.includes(id) => Some(start_tick),
            _ => None,
        }
    }

    pub(crate) fn waveform(&self, id: u64) -> Option<(&[f32], u32)> {
        let take = if self.track_id == id {
            self.audio.as_ref()?
        } else {
            &self.extra_audio.iter().find(|(tid, _)| *tid == id)?.1
        };
        Some((&take.peaks_done, take.sample_rate))
    }

    fn source(&self) -> &'static str {
        match (self.audio.is_some(), self.midi.is_empty()) {
            (true, false) => "audio and MIDI",
            (true, true) => "audio",
            _ => "MIDI",
        }
    }
}

#[derive(Default)]
struct MidiRecording {
    track_id: u64,
    active_notes: HashMap<(MidiSource, u8), (u64, u8)>,
    notes: Vec<MidiNote>,
    control_events: Vec<MidiControlPoint>,
}

#[derive(Default)]
struct StoppedMidi {
    tracks: Vec<MidiRecording>,
    start_tick: u64,
    loop_len_ticks: u64,
    rel_end: u64,
    punch_in: bool,
    punch_limit: Option<u64>,
    overdub: bool,
}

/// Audio captured from the input while recording.
#[derive(Default)]
struct AudioTake {
    map: daw_engine::InputChannelMap,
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
    gaps: Vec<(u64, u64)>,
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

/// Most audio, in bytes, the takes of one recording may hold in memory while
/// their journals lag behind, fail or could not start (about 1.5 hours of one
/// stereo take at 48 kHz). Past it the recording stops and keeps everything
/// captured so far, rather than growing until the app runs out of memory.
pub(super) const MAX_PENDING_TAKE_BYTES: usize = 2 << 30;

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

    /// Appends silence for frames dropped since the last drain.
    fn pad_dropped(&mut self, dropped: u64) {
        let gap = dropped.saturating_sub(self.dropped_seen);
        self.dropped_seen = self.dropped_seen.max(dropped);
        if gap > 0 && gap <= u64::from(self.sample_rate) * MAX_DROP_PAD_SECS {
            let at = self.captured_frames();
            if let Some(last) = self.gaps.last_mut().filter(|last| last.1 == at) {
                last.1 += gap;
            } else {
                self.gaps.push((at, at + gap));
            }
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

/// Capture polls and the stop-time residual drain use the same channel
/// selection, first-frame trim and dropout padding for each armed take.
fn apply_drained_raw(
    take: &mut AudioTake,
    raw: &[f32],
    raw_channels: usize,
    dropped: u64,
    elapsed_frames: u64,
) -> Option<String> {
    let mut fresh = Vec::new();
    daw_engine::demux_interleaved(raw, raw_channels, take.map, &mut fresh);
    if take.started {
        take.append_interleaved(&fresh);
        take.pad_dropped(dropped);
    } else {
        // A full ring contains the oldest available frames. Lost frames
        // belong at the end of that batch, including on the first poll.
        let missing = dropped
            .saturating_sub(take.dropped_seen)
            .min(elapsed_frames);
        let missing = if missing <= u64::from(take.sample_rate) * MAX_DROP_PAD_SECS {
            missing
        } else {
            0
        };
        take.append_first_drain(&fresh, elapsed_frames - missing);
        take.dropped_seen = dropped - missing;
        take.pad_dropped(dropped);
        take.started = elapsed_frames > 0;
    }
    take.sync_journal()
}

/// Where a parked take's audio lives. A take that reached the journal is
/// parked as its finished WAV (the journal is the only copy then, so it is
/// never freed from RAM only to be lost); the in-memory variant remains for
/// tests and for the rare case where the journal could not be started.
pub(super) enum ParkedSamples {
    Memory(Vec<f32>),
    /// A detached or failed journal must keep both its ordered parts
    /// and its unsent samples. Never adopt a prefix as a whole take.
    Pending {
        tail: Vec<f32>,
        expected: usize,
        offset_ms: f32,
    },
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
            Self::Memory(samples) | Self::Pending { tail: samples, .. } => {
                samples.len() * size_of::<f32>()
            }
            Self::File { .. } => 0,
        }
    }
}

/// A finished audio take that could not be saved yet. The record session is
/// already gone (transport is unlocked); the take waits here until it is
/// retried, saved to a chosen path, or discarded.
pub(super) struct UnsavedTake {
    max_frames: Option<usize>,
    track_id: u64,
    start_tick: u64,
    /// Interleaved stereo audio and its location (memory or finished WAV).
    source: ParkedSamples,
    /// Keeps the journal locked whenever the take is still referenced by
    /// this session. May cover only a prefix of an in-memory take.
    recovery: Option<FinishedJournal>,
    sample_rate: u32,
    dropped: u64,
    gaps: Vec<(f64, f64)>,
    stream_errors: u64,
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
    /// Exclusive punch boundary in input frames, after latency correction.
    max_frames: Option<usize>,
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
    midi: StoppedMidi,
    finished: mpsc::Receiver<Vec<FinalizedTake>>,
}

/// Loop and tempo captured when a take starts. The take's loop passes and
/// tick positions are measured against them, so they stay fixed until the
/// take ends (see [`DawApp::enforce_timing_lock`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimingLock {
    pub(crate) loop_region: daw_core::LoopRegion,
    punch_region: daw_core::PunchRegion,
    pub(crate) bpm: f64,
    pub(crate) tempo_points: Vec<daw_core::TempoPoint>,
    signature: daw_core::TimeSignature,
    signature_points: Vec<daw_core::SignaturePoint>,
}

impl TimingLock {
    fn of(project: &daw_core::Project) -> Self {
        Self {
            loop_region: project.transport.loop_region,
            punch_region: project.transport.punch_region,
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
    /// Engine loop counter at arm, so earlier playback never enters this take.
    wrap_origin: Option<u64>,
    /// Tick where an in-progress punch recording stops automatically.
    punch_out_tick: Option<u64>,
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
    pub(crate) panel_meter: Option<daw_engine::InputChannelMap>,
    pub(crate) monitor_routes: Vec<(u64, daw_engine::InputChannelMap)>,
    /// Smoothed input peak for the status-bar meter.
    pub(crate) input_level: f32,
    pub(crate) available_inputs: Vec<daw_engine::OutputDeviceInfo>,
    /// Input devices were listed once (the list is fetched lazily; it can be slow).
    pub(crate) inputs_listed: bool,
    pub(crate) session: Option<RecordSession>,
    finalization: Option<RecordingFinalization>,
    pub(crate) save_after_finalization: Option<bool>,
    /// A Save As destination chosen while a take was finalizing: `(path,
    /// overwrite, before_action)`. Written once the take has landed, so the
    /// file never claims to be saved without the recording.
    pub(crate) save_as_after_finalization: Option<(PathBuf, bool, bool)>,
    /// Finished takes that failed to save (one per track of a multi-track
    /// recording); parked until retried or discarded. Every failed take
    /// gets its own slot so a disk-full stop never drops sibling tracks.
    pub(crate) unsaved_takes: Vec<UnsavedTake>,
    /// Leases for published takes whose immediate recovery write failed.
    /// Retire these only once the saved project actually references the take.
    awaiting_save: Vec<(PathBuf, FinishedJournal)>,
    /// The banner's Discard was clicked: ask before deleting the parked
    /// takes, which are the only copies of those performances.
    pub(crate) confirm_discard: bool,
    /// `(device, host, output rate)` of the last failed input open. While the
    /// key still matches, `update_live_input` does not retry every frame;
    /// toggling monitoring/testing or changing device/backend clears it.
    pub(crate) input_failure: Option<(Option<String>, Option<daw_engine::HostId>, Option<u32>)>,
    /// Loop/tempo frozen for the take in progress (`None` without a session).
    pub(crate) timing_lock: Option<TimingLock>,
}

impl RecordingState {
    pub(crate) fn protects_track(&self, id: u64) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.includes(id))
            || self
                .finalization
                .as_ref()
                .is_some_and(|job| job.midi.tracks.iter().any(|take| take.track_id == id))
    }

    pub(crate) fn is_finalizing(&self) -> bool {
        self.finalization.is_some()
    }

    pub(crate) fn timing_locked(&self) -> bool {
        self.session.is_some() || self.is_finalizing()
    }

    /// Starts with the record settings saved in `settings`.
    pub(crate) fn new(settings: &app_settings::AppSettings) -> Self {
        Self {
            count_in_bars: settings.count_in_bars,
            pre_roll_bars: settings.pre_roll_bars,
            pending_punch: None,
            wrap_origin: None,
            punch_out_tick: None,
            midi_overdub: settings.midi_overdub,
            input_device: settings.input_device.clone(),
            input_channel_map: settings.input_channels,
            offset_ms: settings.record_offset_ms,
            calibrated_path: settings.calibrated_path.clone(),
            live_input: None,
            input_testing: false,
            monitor_audio: false,
            panel_meter: None,
            monitor_routes: Vec::new(),
            input_level: 0.0,
            available_inputs: Vec::new(),
            inputs_listed: false,
            session: None,
            finalization: None,
            save_after_finalization: None,
            save_as_after_finalization: None,
            unsaved_takes: Vec::new(),
            awaiting_save: Vec::new(),
            confirm_discard: false,
            input_failure: None,
            timing_lock: None,
        }
    }
}

pub(crate) fn audio_map(source: daw_core::TrackInputSource) -> Option<daw_engine::InputChannelMap> {
    use daw_core::TrackInputSource::*;
    match source {
        Midi => None,
        AudioMono(ch) => Some(daw_engine::InputChannelMap::Mono(ch)),
        AudioStereo(ch) => Some(daw_engine::InputChannelMap::StereoPair(ch)),
    }
}

pub(crate) fn audio_source(map: daw_engine::InputChannelMap) -> daw_core::TrackInputSource {
    match map {
        daw_engine::InputChannelMap::Mono(ch) => daw_core::TrackInputSource::AudioMono(ch),
        daw_engine::InputChannelMap::StereoPair(ch) => daw_core::TrackInputSource::AudioStereo(ch),
    }
}

/// Monitoring controls only the live instrument path. A silent armed
/// track must still receive the separate timestamped recording queue.
fn monitors_live_midi(track: &daw_core::Track) -> bool {
    track.armed
        && track.monitor_input
        && track.accepts_clips()
        && track.input_source == daw_core::TrackInputSource::Midi
}

/// Recording target: the armed clip-accepting track, else the selected
/// track when it can accept clips. Group/return/frozen selections are
/// refused by name instead of silently capturing into a track that cannot
/// hold the take.
pub(crate) fn recording_target(
    project: &Project,
    selected: Option<u64>,
) -> Result<u64, &'static str> {
    if let Some(track) = selected
        .and_then(|id| project.track(id))
        .filter(|t| t.armed && t.accepts_clips())
    {
        return Ok(track.id);
    }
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
