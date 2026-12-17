use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO, SYNTHESIZER};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};

use crate::dsp::{Smoothed, db_to_gain};
use crate::framework::{Kernel, PITCH_BEND_RANGE, ParamSpec, PluginInfo, Unit};

pub const GM_PLAYER_ID: &str = "org.overdaw.gm-player";
pub const SOUNDFONT_MAGIC: &[u8; 4] = b"ODSF";
/// A project can reference any path; refuse to feed an unbounded blob into
/// `rustysynth`. MuseScore General is ~215 MB, so 512 MiB leaves headroom.
const MAX_SOUNDFONT_BYTES: u64 = 512 * 1024 * 1024;
const SOUNDFONT_HEADER_BYTES: usize = 12;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SoundFontLoadError {
    Unreadable,
    TooLarge,
    NotSoundFont,
    Parse,
}

impl SoundFontLoadError {
    fn message(self) -> &'static str {
        match self {
            Self::Unreadable => "SoundFont could not be opened",
            Self::TooLarge => "SoundFont is larger than the 512 MiB limit",
            Self::NotSoundFont => "file is not a SoundFont2 RIFF/sfbk container",
            Self::Parse => "SoundFont2 parse failed",
        }
    }
}

fn load_soundfont_cached(path: &Path) -> Result<Arc<SoundFont>, SoundFontLoadError> {
    let cache = SOUNDFONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = path.to_path_buf();
    if let Ok(guard) = cache.lock()
        && let Some(existing) = guard.get(&key).and_then(Weak::upgrade)
    {
        return Ok(existing);
    }
    let sf = read_soundfont(path)?;
    if let Ok(mut guard) = cache.lock() {
        remember_weak(&mut guard, key, &sf);
    }
    Ok(sf)
}

/// Validate the selected file itself, not a previously cached instance
/// at the same path. Called from setup or offline preflight, never render.
pub fn validate_soundfont(path: &Path) -> Result<(), &'static str> {
    read_soundfont(path)
        .map(drop)
        .map_err(SoundFontLoadError::message)
}

fn read_soundfont(path: &Path) -> Result<Arc<SoundFont>, SoundFontLoadError> {
    let metadata = std::fs::metadata(path).map_err(|_| SoundFontLoadError::Unreadable)?;
    if metadata.len() > MAX_SOUNDFONT_BYTES {
        return Err(SoundFontLoadError::TooLarge);
    }
    let mut file = File::open(path).map_err(|_| SoundFontLoadError::Unreadable)?;
    let mut header = [0_u8; SOUNDFONT_HEADER_BYTES];
    file.read_exact(&mut header)
        .map_err(|_| SoundFontLoadError::NotSoundFont)?;
    if &header[..4] != b"RIFF" || &header[8..12] != b"sfbk" {
        return Err(SoundFontLoadError::NotSoundFont);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| SoundFontLoadError::Unreadable)?;
    let mut reader = BufReader::new(file);
    let sf = Arc::new(SoundFont::new(&mut reader).map_err(|_| SoundFontLoadError::Parse)?);
    Ok(sf)
}

pub struct GmPlayer {
    sample_rate: f32,
    synth: Option<Synthesizer>,
    last_program: i32,
    last_bank: i32,
    /// RustySynth applies CC0 immediately; MIDI Bank Select is pending
    /// until the next Program Change. The SoundFont bank is the coarse byte.
    pending_bank_msb: i32,
    last_drum_mode: bool,
    last_reverb_cc: i32,
    last_chorus_cc: i32,
    level: Smoothed,
    /// Active CLAP note IDs per key. rustysynth has no note-ID parameter, so
    /// this refcount only defers note-off until the last same-key ID ends.
    active_ids: [u16; 128],
    /// Last load failure, for diagnostics (the rack surfaces the fail-closed
    /// mount; this keeps the reason available to tests/support).
    load_error: Option<&'static str>,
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
            synth.reset();
            self.active_ids.fill(0);
            self.last_drum_mode = drum_mode;
            self.pending_bank_msb = 0;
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
            // The host's Bank control still updates the instrument immediately.
            synth.process_midi_message(ch, 0xB0, 0, bank);
            self.last_bank = bank;
            self.pending_bank_msb = bank;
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
            pending_bank_msb: 0,
            last_drum_mode: false,
            last_reverb_cc: -1,
            last_chorus_cc: -1,
            level: Smoothed::new(0.015, sample_rate.max(1.0)),
            active_ids: [0; 128],
            load_error: None,
        }
    }

    fn reset(&mut self) {
        if let Some(synth) = &mut self.synth {
            // Clear buffered audio, pedals, bend, bank, volume and pan. The
            // cached parameter values below must be resynced on the next span.
            synth.reset();
        }
        self.last_program = -1;
        self.last_bank = -1;
        self.pending_bank_msb = 0;
        self.last_reverb_cc = -1;
        self.last_chorus_cc = -1;
        self.active_ids.fill(0);
        self.load_error = None;
        self.level.reset();
    }

    fn load_extra(&mut self, data: &[u8]) {
        // Auto-discovery is for an unconfigured player only. Never
        // substitute another bank when the project explicitly selected one.
        let candidates = parse_soundfont_path(data)
            .map(PathBuf::from)
            .or_else(find_available_soundfont);
        let sr = (self.sample_rate.round() as i32).clamp(16_000, 192_000);
        let settings = SynthesizerSettings::new(sr);
        let mut last_error = SoundFontLoadError::Unreadable;
        for path in candidates.into_iter() {
            let sf = match load_soundfont_cached(&path) {
                Ok(sf) => sf,
                Err(err) => {
                    last_error = err;
                    continue;
                }
            };
            let Some(synth) = Synthesizer::new(&sf, &settings).ok() else {
                last_error = SoundFontLoadError::Parse;
                continue;
            };
            self.synth = Some(synth);
            self.pending_bank_msb = 0;
            self.load_error = None;
            self.last_program = -1;
            self.last_bank = -1;
            self.last_reverb_cc = -1;
            self.last_chorus_cc = -1;
            return;
        }
        self.synth = None;
        self.load_error = Some(last_error.message());
    }

    fn sync_params(&mut self, params: &[f32]) {
        if params.len() >= PARAMS.len() {
            self.apply_program_and_cc(params);
        }
    }

    fn note_on(&mut self, key: u8, velocity: f32) {
        self.note_on_with_id(key, velocity, None);
    }

    fn note_on_with_id(&mut self, key: u8, velocity: f32, note_id: Option<u32>) {
        let key = key.min(127);
        if note_id.is_some() {
            let count = &mut self.active_ids[usize::from(key)];
            *count = count.saturating_add(1);
        }
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            let vel = (velocity.clamp(0.0, 1.0) * 127.0).round().clamp(1.0, 127.0) as i32;
            synth.note_on(ch, i32::from(key), vel);
        }
    }

    fn note_off(&mut self, key: u8) {
        self.note_off_with_id(key, None);
    }

    fn note_off_with_id(&mut self, key: u8, note_id: Option<u32>) {
        let key = key.min(127);
        if note_id.is_some() {
            let count = &mut self.active_ids[usize::from(key)];
            *count = count.saturating_sub(1);
            if *count > 0 {
                return;
            }
        } else {
            self.active_ids[usize::from(key)] = 0;
        }
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            synth.note_off(ch, i32::from(key));
        }
    }

    fn handles_sustain(&self) -> bool {
        true
    }

    fn control_change(&mut self, cc: u8, value: u8) {
        if cc == 0 {
            self.pending_bank_msb = i32::from(value.min(127));
            return;
        }
        // RustySynth's SF2 bank mapping has no LSB. The sequencer still
        // forwards both standard bank selectors to MIDI-capable receivers.
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            synth.process_midi_message(ch, 0xB0, i32::from(cc.min(127)), i32::from(value.min(127)));
        }
    }

    fn program_change(&mut self, program: u8) {
        let ch = self.channel();
        if let Some(synth) = &mut self.synth {
            // The parameter cache tracks host automation, not MIDI. A
            // subsequent render must not immediately undo this patch.
            synth.process_midi_message(ch, 0xb0, 0, self.pending_bank_msb);
            synth.process_midi_message(ch, 0xc0, i32::from(program.min(127)), 0);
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
        // SoundFont release envelopes plus rustysynth's reverb/chorus can
        // exceed two seconds on pads and slow-attack patches.
        (4.0 * self.sample_rate).round() as u32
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

    fn temp_soundfont(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("overdaw-sf-{}-{nanos}-{name}", std::process::id()))
    }

    #[test]
    fn soundfont_loader_rejects_wrong_magic_and_oversized_files() {
        let path = temp_soundfont("bad.sf2");
        std::fs::write(&path, b"not a soundfont").unwrap();
        assert_eq!(
            load_soundfont_cached(&path).unwrap_err(),
            SoundFontLoadError::NotSoundFont
        );
        let _ = std::fs::remove_file(&path);

        let path = temp_soundfont("huge.sf2");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_SOUNDFONT_BYTES + 1).unwrap();
        drop(file);
        assert_eq!(
            load_soundfont_cached(&path).unwrap_err(),
            SoundFontLoadError::TooLarge
        );
        let _ = std::fs::remove_file(&path);

        let path = temp_soundfont("truncated.sf2");
        std::fs::write(&path, b"RIFF\x00\x00\x00\x00sfbk").unwrap();
        assert_eq!(
            load_soundfont_cached(&path).unwrap_err(),
            SoundFontLoadError::Parse
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn gm_choke_clears_pending_ids_and_controller_state_before_retrigger() {
        let mut player = GmPlayer::new(48_000.0, 256);
        player.load_extra(&[]);
        let params = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        player.sync_params(&params);
        player.note_on_with_id(60, 0.9, Some(1));
        player.control_change(64, 127);
        player.control_change(7, 0);
        player.pitch_bend(1.0);
        assert_no_alloc(|| player.choke());
        assert_eq!(player.active_ids[60], 0);
        player.sync_params(&params);
        player.note_on_with_id(60, 0.9, Some(2));
        if player.synth.is_some() {
            let mut l = [0.0; 256];
            let mut r = [0.0; 256];
            let mut peak = 0.0_f32;
            for _ in 0..16 {
                player.render(&params, &mut l, &mut r);
                peak = l.iter().chain(&r).fold(peak, |p, s| p.max(s.abs()));
            }
            assert!(
                peak > 0.0001,
                "old channel volume must not mute the new voice"
            );
        }
        player.note_off_with_id(60, Some(2));
        assert_eq!(player.active_ids[60], 0);
    }

    #[test]
    fn gm_active_id_refcount_defers_note_off_until_the_last_id() {
        let mut player = GmPlayer::new(48_000.0, 256);
        player.note_on_with_id(60, 0.8, Some(1));
        player.note_on_with_id(60, 0.8, Some(2));
        assert_eq!(player.active_ids[60], 2);
        player.note_off_with_id(60, Some(1));
        assert_eq!(player.active_ids[60], 1);
        player.note_off_with_id(60, Some(2));
        assert_eq!(player.active_ids[60], 0);
    }
}
