//! Live chord-name detection from a set of MIDI pitches (Feature 2):
//! pitch-class mask matching against common chord templates, with
//! root-position preference and slash notation for inversions.

const SHARP_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
];
const FLAT_NAMES: [&str; 12] = [
    "C", "D♭", "D", "E♭", "E", "F", "G♭", "G", "A♭", "A", "B♭", "B",
];

// (bitmask of intervals relative to root 0..11, suffix, preference bonus)
const CHORD_TEMPLATES: &[(u16, &str, i32)] = &[
    (0b0000_1001_0001, "", 10),     // major triad: 0, 4, 7
    (0b0000_1000_1001, "m", 10),    // minor triad: 0, 3, 7
    (0b0000_1000_0001, "5", 5),     // power chord: 0, 7
    (0b0000_1010_0001, "sus4", 8),  // 0, 5, 7
    (0b0000_1000_0101, "sus2", 8),  // 0, 2, 7
    (0b0000_0100_1001, "dim", 8),   // 0, 3, 6
    (0b0001_0001_0001, "aug", 8),   // 0, 4, 8
    (0b1000_1001_0001, "maj7", 11), // 0, 4, 7, 11
    (0b0100_1001_0001, "7", 11),    // 0, 4, 7, 10
    (0b0100_1000_1001, "m7", 11),   // 0, 3, 7, 10
    (0b1000_1000_1001, "mMaj7", 9), // 0, 3, 7, 11
    (0b0010_0100_1001, "dim7", 9),  // 0, 3, 6, 9
    (0b0100_0100_1001, "m7♭5", 10), // 0, 3, 6, 10
    (0b0010_1001_0001, "6", 9),     // 0, 4, 7, 9
    (0b0010_1000_1001, "m6", 9),    // 0, 3, 7, 9
    (0b0000_1001_0101, "add9", 9),  // 0, 2, 4, 7
    (0b0000_1000_1101, "madd9", 9), // 0, 2, 3, 7
    (0b0100_1010_0001, "7sus4", 9), // 0, 5, 7, 10
    (0b1000_1001_0101, "maj9", 10), // 0, 2, 4, 7, 11
    (0b0100_1001_0101, "9", 10),    // 0, 2, 4, 7, 10
    (0b0100_1000_1101, "m9", 10),   // 0, 2, 3, 7, 10
    (0b0010_1001_0101, "6/9", 8),   // 0, 2, 4, 7, 9
];

/// Identifies a chord symbol (e.g. `Cmaj7`, `Dm/F`, `F♯m9`) from MIDI pitches.
#[must_use]
pub(crate) fn detect_chord(pitches: &[u8], use_flats: bool) -> Option<String> {
    let &bass_pitch = pitches.iter().min()?;
    let bass_pc = bass_pitch % 12;

    let mut mask: u16 = 0;
    for &p in pitches {
        mask |= 1_u16 << (p % 12);
    }
    if mask.count_ones() < 2 {
        return None;
    }

    let names = if use_flats { &FLAT_NAMES } else { &SHARP_NAMES };
    let mut best: Option<(i32, u8, &'static str)> = None;

    for root in 0_u8..12 {
        if mask & (1_u16 << root) == 0 {
            continue;
        }
        // Rotate pitch-class mask so `root` sits at bit 0.
        let r = u32::from(root);
        let shifted = ((mask >> r) | (mask << (12 - r))) & 0x0FFF;

        for &(tmpl, suffix, bonus) in CHORD_TEMPLATES {
            if shifted == tmpl {
                let root_pos_bonus = if root == bass_pc { 20 } else { 0 };
                let score = bonus + root_pos_bonus;
                if best.is_none_or(|(b_score, _, _)| score > b_score) {
                    best = Some((score, root, suffix));
                }
            }
        }
    }

    let (_, root, suffix) = best?;
    let root_name = names[usize::from(root)];
    if root == bass_pc {
        Some(format!("{root_name}{suffix}"))
    } else {
        Some(format!(
            "{root_name}{suffix}/{}",
            names[usize::from(bass_pc)]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_triads_sevenths_and_inversions() {
        assert_eq!(detect_chord(&[60, 64, 67], false).as_deref(), Some("C"));
        assert_eq!(detect_chord(&[64, 67, 72], false).as_deref(), Some("C/E"));
        assert_eq!(
            detect_chord(&[62, 65, 69, 72], true).as_deref(),
            Some("Dm7")
        );
        assert_eq!(
            detect_chord(&[60, 64, 67, 71, 74], false).as_deref(),
            Some("Cmaj9")
        );
        assert_eq!(detect_chord(&[60], false), None);
    }
}
