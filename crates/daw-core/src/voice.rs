//! Single source of note-instance identity.
//!
//! Project notes carry stable 64-bit IDs. Playback derives further IDs from
//! them — one per loop repetition, chord interval or arpeggiator step — and
//! every layer must agree on how, or derived voices collide (the old
//! loop-iteration bit-packing and the chord XOR overlapped in bits 60–62).
//! Derivation here mixes the base ID with a salt through a 64-bit finalizer,
//! so derived IDs are deterministic, distinct per salt, and never collide
//! with each other in practice. Plug-in-facing IDs (31-bit CLAP note IDs) are
//! allocated separately per voice by the host, never truncated from these.

/// What a derived note instance is relative to its source note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSalt {
    /// The `n`-th repetition (`n >= 1`) of a looped clip's note.
    LoopIteration(u64),
    /// The chord tone at interval position `n` (Chord Note FX).
    ChordInterval(u8),
}

impl NoteSalt {
    const fn tag_and_value(self) -> (u64, u64) {
        match self {
            Self::LoopIteration(n) => (1, n),
            Self::ChordInterval(n) => (2, n as u64),
        }
    }
}

/// SplitMix64 finalizer: a bijective avalanche mix of 64 bits.
const fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic ID of a note instance derived from `base` by `salt`.
#[must_use]
pub const fn derive_note_id(base: u64, salt: NoteSalt) -> u64 {
    let (tag, value) = salt.tag_and_value();
    // Mixing the salt first keeps (base, salt) pairs with equal sums apart.
    mix64(base ^ mix64(tag.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ value.rotate_left(17)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn derived_ids_are_deterministic_and_distinct_from_the_base() {
        let a = derive_note_id(42, NoteSalt::LoopIteration(1));
        assert_eq!(a, derive_note_id(42, NoteSalt::LoopIteration(1)));
        assert_ne!(a, 42);
        assert_ne!(a, derive_note_id(42, NoteSalt::ChordInterval(1)));
        assert_ne!(a, derive_note_id(43, NoteSalt::LoopIteration(1)));
    }

    #[test]
    fn realistic_id_space_has_no_collisions() {
        // Project-allocated note IDs are small sequential integers; derive
        // every loop repetition and chord voice of each, plus chord voices
        // of the repetitions (Chord FX on a looped clip).
        let mut seen = HashSet::new();
        for base in 1..2_000_u64 {
            assert!(seen.insert(base));
            for iter in 1..64 {
                let looped = derive_note_id(base, NoteSalt::LoopIteration(iter));
                assert!(seen.insert(looped), "loop collision {base}/{iter}");
                for interval in 0..4 {
                    let chord = derive_note_id(looped, NoteSalt::ChordInterval(interval));
                    assert!(
                        seen.insert(chord),
                        "chord collision {base}/{iter}/{interval}"
                    );
                }
            }
            for interval in 0..4 {
                let chord = derive_note_id(base, NoteSalt::ChordInterval(interval));
                assert!(seen.insert(chord), "chord collision {base}/{interval}");
            }
        }
        assert!(seen.len() > 600_000);
    }
}
