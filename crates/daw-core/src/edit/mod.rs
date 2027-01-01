//! The one shared place for project edits and Undo/Redo.
//!
//! Every surface that changes a [`Project`] (the desktop UI, the MCP
//! Co-Producer, recording, live automation writing) records its undo steps
//! through [`EditLog`], so the rules below are written once:
//!
//! - what counts as a change ([`undoable_change`], [`unsaved_change`]),
//! - when an edit becomes an undo step and how steps merge (drags, plug-in
//!   knob gestures, automation write batches, recorded takes),
//! - when an edit is rolled back because the project would become too
//!   large to save,
//! - whether the project has unsaved changes.
//!
//! The log never owns the project: callers keep their `Project` and pass it
//! in. It also never touches the audio engine; it reports which engine
//! state an edit invalidated ([`EditSync`]) and the caller resyncs.
//!
//! Undo is snapshot based ([`UndoHistory`]): each step stores the whole
//! project (tracks are shared copy-on-write, so unchanged tracks cost a
//! pointer), which means undo can never drift from what the edit did.

pub mod history;
mod log;

pub use history::{UndoHistory, describe_change};
pub use log::{BatchEnd, CommitKind, CommitOutcome, EditLog, FrameOutcome, GestureKey, UndoStep};

use crate::model::Project;

/// Engine state an edit invalidated, so the host knows what to resync.
/// Combine with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EditSync(u8);

impl EditSync {
    /// Nothing beyond what the edit sent itself.
    pub const NONE: Self = Self(0);
    /// Notes, controllers and automation (recompile and swap the sequence).
    pub const SEQUENCE: Self = Self(1);
    /// Audio clip schedule.
    pub const AUDIO: Self = Self(1 << 1);
    /// Tempo map.
    pub const TEMPO: Self = Self(1 << 2);
    /// Mounted plug-ins (insert/remove/reorder/state).
    pub const CLAP: Self = Self(1 << 3);
    /// Every track's mixer/routing/modulator state (full engine resync).
    pub const TRACKS: Self = Self(1 << 4);
    /// Modulator targets and learned-CC ownership (after plug-in refs change).
    pub const MODULATION: Self = Self(1 << 5);
    /// Plug-ins plus the sequence that addresses their parameters, and the
    /// modulator/CC state that references their slot/UIDs.
    pub const PLUGINS: Self = Self(Self::CLAP.0 | Self::SEQUENCE.0 | Self::MODULATION.0);

    /// Whether every flag of `other` is set (`false` for an empty `other`).
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    /// Whether no flag is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Adds `other`'s flags.
    pub fn merge(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl std::ops::BitOr for EditSync {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for EditSync {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Whether going from `a` to `b` is a change worth an undo step: anything
/// that [`unsaved_change`] counts, plus the session-only device A/B slots
/// (users expect to undo an A/B capture even though it is never saved).
#[must_use]
pub fn undoable_change(a: &Project, b: &Project) -> bool {
    a.device_comparisons != b.device_comparisons || unsaved_change(a, b)
}

/// Whether `a` and `b` differ in anything that is saved to disk. Playback
/// state (playing, playhead), the on-disk format version, legacy fields that
/// loading migrates away, and the session-only A/B slots are ignored.
#[must_use]
pub fn unsaved_change(a: &Project, b: &Project) -> bool {
    // Destructured so a new persistent field fails to compile until it is listed here.
    let Project {
        song_lab,
        journal_id,
        phrase_links,
        name,
        format_version: _,
        transport,
        tempo_points,
        signature_points,
        tracks,
        next_id,
        master_volume,
        mixes,
        // Legacy switches: always migrated off on load, never edited.
        master_delay: _,
        master_reverb: _,
        master_effects,
        markers,
        master_mono,
        master_volume_automation,
        master_automation_mode,
        master_param_automation,
        midi_mappings,
        device_comparisons: _, // Session-only A/B scratch slots.
    } = a;
    let crate::TransportState {
        playing: _,
        bpm,
        loop_region,
        punch_region,
        time_signature,
        playhead_tick: _,
    } = transport;
    *song_lab != b.song_lab
        || *journal_id != b.journal_id
        || *phrase_links != b.phrase_links
        || *name != b.name
        || *tracks != b.tracks
        || *next_id != b.next_id
        || *mixes != b.mixes
        || *master_volume != b.master_volume
        || *master_effects != b.master_effects
        || *master_mono != b.master_mono
        || *master_volume_automation != b.master_volume_automation
        || *master_automation_mode != b.master_automation_mode
        || *master_param_automation != b.master_param_automation
        || *midi_mappings != b.midi_mappings
        || *markers != b.markers
        || *bpm != b.transport.bpm
        || *tempo_points != b.tempo_points
        || *signature_points != b.signature_points
        || *loop_region != b.transport.loop_region
        || *punch_region != b.transport.punch_region
        || *time_signature != b.transport.time_signature
}

#[cfg(test)]
mod tests;
