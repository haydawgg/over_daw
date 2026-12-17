use super::*;

/// Scale used to highlight piano-roll rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleKind {
    Major,
    NaturalMinor,
    HarmonicMinor,
    Dorian,
    Mixolydian,
    MajorPentatonic,
    MinorPentatonic,
}

impl ScaleKind {
    pub const ALL: [Self; 7] = [
        Self::Major,
        Self::NaturalMinor,
        Self::HarmonicMinor,
        Self::Dorian,
        Self::Mixolydian,
        Self::MajorPentatonic,
        Self::MinorPentatonic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Major => "Major",
            Self::NaturalMinor => "Minor",
            Self::HarmonicMinor => "Harmonic Minor",
            Self::Dorian => "Dorian",
            Self::Mixolydian => "Mixolydian",
            Self::MajorPentatonic => "Major Pentatonic",
            Self::MinorPentatonic => "Minor Pentatonic",
        }
    }

    /// Semitones above the root that belong to the scale.
    fn degrees(self) -> &'static [u8] {
        match self {
            Self::Major => &[0, 2, 4, 5, 7, 9, 11],
            Self::NaturalMinor => &[0, 2, 3, 5, 7, 8, 10],
            Self::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Self::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Self::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
            Self::MajorPentatonic => &[0, 2, 4, 7, 9],
            Self::MinorPentatonic => &[0, 3, 5, 7, 10],
        }
    }
}

/// Chord quality that can be inserted at the playhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordKind {
    Major,
    Minor,
    Major7,
    Minor7,
    Dominant7,
    CustomDim,
    Augmented,
    Sus4,
    Sus2,
}

impl ChordKind {
    pub const ALL: [Self; 9] = [
        Self::Major,
        Self::Minor,
        Self::Major7,
        Self::Minor7,
        Self::Dominant7,
        Self::CustomDim,
        Self::Augmented,
        Self::Sus4,
        Self::Sus2,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Major => "Major",
            Self::Minor => "Minor",
            Self::Major7 => "Major 7",
            Self::Minor7 => "Minor 7",
            Self::Dominant7 => "Dominant 7",
            Self::CustomDim => "Diminished",
            Self::Augmented => "Augmented",
            Self::Sus4 => "Sus4",
            Self::Sus2 => "Sus2",
        }
    }

    /// Semitones above the root that make up the chord.
    #[must_use]
    pub const fn intervals(self) -> &'static [u8] {
        match self {
            Self::Major => &[0, 4, 7],
            Self::Minor => &[0, 3, 7],
            Self::Major7 => &[0, 4, 7, 11],
            Self::Minor7 => &[0, 3, 7, 10],
            Self::Dominant7 => &[0, 4, 7, 10],
            Self::CustomDim => &[0, 3, 6],
            Self::Augmented => &[0, 4, 8],
            Self::Sus4 => &[0, 5, 7],
            Self::Sus2 => &[0, 2, 7],
        }
    }
}

/// Chord tones for `kind` built around middle C (MIDI 60).
///
/// `root_pitch_class` is normalized modulo 12, so pitches wrap into the
/// octave above middle C (e.g. B major is B4, D#5, F#5). Any pitch above
/// 127 is dropped defensively, though the middle-C voicing cannot reach it.
pub(super) fn chord_pitches(root_pitch_class: u8, kind: ChordKind) -> Vec<u8> {
    let base = 60u16 + u16::from(root_pitch_class % 12);
    kind.intervals()
        .iter()
        .filter_map(|&interval| {
            let pitch = base + u16::from(interval);
            (pitch <= 127).then_some(pitch as u8)
        })
        .collect()
}

/// The editable tick bound of a clip: for a looped clip, only its first
/// loop cycle is editable — later repeats are playback copies, and notes
/// authored there would never sound (compilation expands only the first
/// cycle). Unlooped clips edit across their full length.
pub(super) fn editable_clip_ticks(clip: &daw_core::Clip) -> u64 {
    if clip.looped {
        clip.loop_cycle_ticks().min(clip.length_ticks.max(1))
    } else {
        clip.length_ticks
    }
}

/// Inserts every tone of the chord at `start_tick` (clip-local), truncated
/// to the clip end, and returns the new note IDs.
///
/// Returns an empty vec without modifying the project when the clip is
/// missing, `start_tick` is at/past the clip end, or `duration_ticks` is 0.
/// Frozen tracks are left alone because [`Project::add_note`] goes through
/// `clip_mut`, which refuses frozen tracks.
pub(super) fn insert_chord(
    project: &mut Project,
    (track_id, clip_id): (u64, u64),
    channel: Option<u8>,
    root_pc: u8,
    kind: ChordKind,
    start_tick: u64,
    duration_ticks: u64,
) -> Vec<u64> {
    if duration_ticks == 0 {
        return Vec::new();
    }
    let Some(clip_length) = project.clip(track_id, clip_id).map(editable_clip_ticks) else {
        return Vec::new();
    };
    if start_tick >= clip_length {
        return Vec::new();
    }
    let duration = duration_ticks.min(clip_length - start_tick);
    if duration == 0 {
        return Vec::new();
    }
    let mut ids = Vec::new();
    for pitch in chord_pitches(root_pc, kind) {
        if let Some(id) = project
            .add_note_with_channel(track_id, clip_id, pitch, 100, start_tick, duration, channel)
        {
            ids.push(id);
        }
    }
    ids
}

pub(super) const KEY_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];

/// Where `pitch` sits in a scale: `None` outside it, `Some(true)` on the root.
pub(super) fn scale_degree(pitch: u8, root: u8, kind: ScaleKind) -> Option<bool> {
    let degree = (pitch % 12 + 12 - root % 12) % 12;
    kind.degrees().contains(&degree).then_some(degree == 0)
}

/// Nearest pitch to `pitch` that lies in the scale (ties resolve upward).
/// Nearest pitch in `visible` (semitone distance, ties to the lower pitch).
pub(super) fn constrain_to_visible(pitch: u8, visible: &[u8]) -> u8 {
    if visible.contains(&pitch) {
        return pitch;
    }
    visible
        .iter()
        .min_by_key(|&&p| ((i16::from(pitch) - i16::from(p)).abs(), i16::from(p)))
        .copied()
        .unwrap_or(pitch)
}

pub(super) fn nearest_scale_pitch(pitch: u8, root: u8, kind: ScaleKind) -> u8 {
    if scale_degree(pitch, root, kind).is_some() {
        return pitch;
    }
    for distance in 1..=12_i16 {
        let up = i16::from(pitch) + distance;
        if up <= 127 && scale_degree(up as u8, root, kind).is_some() {
            return up as u8;
        }
        let down = i16::from(pitch) - distance;
        if down >= 0 && scale_degree(down as u8, root, kind).is_some() {
            return down as u8;
        }
    }
    pitch
}

/// Next in-scale pitch strictly above (`up`) or below `pitch`.
pub(super) fn next_scale_pitch(pitch: u8, root: u8, kind: ScaleKind, up: bool) -> u8 {
    if up {
        ((i16::from(pitch) + 1)..=127)
            .find(|&p| scale_degree(p as u8, root, kind).is_some())
            .unwrap_or(127) as u8
    } else {
        (0..i16::from(pitch))
            .rev()
            .find(|&p| scale_degree(p as u8, root, kind).is_some())
            .unwrap_or(0) as u8
    }
}

/// Mean pitch of a clip's notes (`None` when empty) — the auto-center target.
pub(super) fn mean_pitch(notes: &[daw_core::MidiNote]) -> Option<f32> {
    if notes.is_empty() {
        return None;
    }
    let total: u32 = notes.iter().map(|note| u32::from(note.pitch)).sum();
    Some(total as f32 / notes.len() as f32)
}

/// Visible-row scroll target (row index + 0.5) centring on the notes' mean
/// pitch (C4 when empty). The mean is constrained to the nearest *visible*
/// pitch unconditionally — unlike `constrain_visible_pitch`, which only
/// applies under Scale Lock — so folded views (FoldUsed/FoldScale/DrumKit)
/// never target `pitch_row`'s invisible-pitch fallback past the canvas.
pub(super) fn center_scroll_row(notes: &[daw_core::MidiNote], visible: &[u8]) -> f32 {
    if visible.is_empty() {
        return 0.5;
    }
    let target = mean_pitch(notes).map_or(60, |mean| mean.round().clamp(0.0, 127.0) as u8);
    let target = constrain_to_visible(target, visible);
    pitch_row(target, visible) as f32 + 0.5
}

/// Whether a scale reads conventionally with flats (minor-family scales).
pub(super) fn scale_uses_flats(kind: ScaleKind) -> bool {
    matches!(
        kind,
        ScaleKind::NaturalMinor | ScaleKind::HarmonicMinor | ScaleKind::MinorPentatonic
    )
}

/// Pitch name honouring the highlighted scale's conventional spelling:
/// flat names (`B♭`, `E♭`, `A♭`, `D♭`, `G♭`) for flat/minor scales, sharps
/// otherwise. Both spellings parse back via [`parse_pitch_name`].
pub(super) fn pitch_name_for_scale(pitch: u8, scale: Option<(u8, ScaleKind)>) -> String {
    const SHARP_NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    const FLAT_NAMES: [&str; 12] = [
        "C", "D♭", "D", "E♭", "E", "F", "G♭", "G", "A♭", "A", "B♭", "B",
    ];
    let names = match scale {
        Some((_, kind)) if scale_uses_flats(kind) => FLAT_NAMES,
        _ => SHARP_NAMES,
    };
    format!(
        "{}{}",
        names[usize::from(pitch % 12)],
        i16::from(pitch / 12) - 1
    )
}

pub(super) fn pitch_name(pitch: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    format!(
        "{}{}",
        NAMES[usize::from(pitch % 12)],
        i16::from(pitch / 12) - 1
    )
}

pub(super) fn parse_pitch_name(input: &str) -> Option<u8> {
    let trimmed = input.trim();
    if let Ok(midi) = trimmed.parse::<u8>() {
        return (midi <= 127).then_some(midi);
    }
    let mut chars = trimmed.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    let base: i16 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    let (accidental, octave_str) =
        if let Some(r) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
            (1_i16, r)
        } else if let Some(r) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
            (-1_i16, r)
        } else {
            (0_i16, rest)
        };
    let octave: i16 = octave_str.trim().parse().ok()?;
    let midi = (octave + 1) * 12 + base + accidental;
    (0..=127).contains(&midi).then_some(midi as u8)
}
