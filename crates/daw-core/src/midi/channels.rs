//! Default-channel allocation for a single-port Standard MIDI File.
use midly::num::u4;

use crate::model::{ClapPluginConfig, Project, Track};

const DRUM: u8 = 9;

pub(super) fn plan(project: &Project) -> impl Iterator<Item = u4> {
    let mut reserved = 1_u16 << DRUM;
    let defaults: Vec<_> = project
        .tracks
        .iter()
        .map(|track| {
            if track.is_group() || track.is_return() {
                return Some(0);
            }
            let (pinned, follows_track) = channel_usage(track);
            reserved |= pinned;
            // No emitted event needs a fallback. An audio-only, empty, muted-clip
            // or fully tagged part must not consume a spare melodic channel.
            if !follows_track {
                return Some(0);
            }
            let fixed = if track.midi_output_channel != 0 {
                Some(track.midi_output_channel.min(15))
            } else if track_is_drum(track) {
                Some(DRUM)
            } else if pinned & 1 != 0 {
                // Zero means auto on a track, but is literal on an imported
                // event. Keep new, untagged edits with its channel-one material.
                Some(0)
            } else {
                None
            };
            if let Some(channel) = fixed {
                reserved |= 1 << channel;
            }
            fixed
        })
        .collect();

    let mut available: Vec<u8> = (0..16).filter(|c| reserved & (1 << c) == 0).collect();
    if available.is_empty() {
        // Sharing is unavoidable if all melodic channels are explicitly in
        // use. Keep the existing deterministic melodic round-robin in that case.
        available.extend((0..16).filter(|&c| c != DRUM));
    }
    let mut round_robin = available.into_iter().cycle();
    defaults.into_iter().map(move |fixed| {
        u4::new(fixed.unwrap_or_else(|| round_robin.next().expect("nonempty melodic pool")))
    })
}

/// Inspect source events just once regardless of how many times they repeat.
/// Only events inside the playable first period reach the SMF writer.
fn channel_usage(track: &Track) -> (u16, bool) {
    let mut pinned = 0_u16;
    let mut follows_track = false;
    for clip in track
        .clips
        .iter()
        .filter(|c| !c.muted && c.length_ticks != 0)
    {
        let limit = if clip.looped {
            clip.loop_cycle_ticks().min(clip.length_ticks)
        } else {
            clip.length_ticks
        };
        let notes = clip
            .notes
            .iter()
            .filter(|n| n.start_tick < limit)
            .map(|n| n.channel);
        let controls = clip
            .control_events
            .iter()
            .filter(|p| p.tick < limit && p.kind.is_persistable())
            .map(|p| p.channel);
        for channel in notes.chain(controls) {
            match channel {
                Some(c) => pinned |= 1 << c.min(15),
                None => follows_track = true,
            }
        }
    }
    (pinned, follows_track)
}

fn track_is_drum(track: &Track) -> bool {
    let is_drum_plugin = |cfg: &ClapPluginConfig| {
        cfg.plugin_id == "org.overdaw.drum-rack"
            || cfg.plugin_id == "org.overdaw.drums"
            || (cfg.plugin_id == "org.overdaw.gm-player" && gm_blob_is_drum(&cfg.state_blob))
    };
    track.clap_instrument.as_ref().is_some_and(is_drum_plugin)
}

fn gm_blob_is_drum(blob: &[u8]) -> bool {
    if blob.len() < 8 || &blob[..4] != b"ODP1" {
        return false;
    }
    let count = u32::from_le_bytes(blob[4..8].try_into().unwrap_or_default()) as usize;
    let mut pos = 8;
    for _ in 0..count {
        let Some(id) = blob
            .get(pos..pos + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap_or_default()))
        else {
            break;
        };
        let value = blob
            .get(pos + 4..pos + 12)
            .map(|b| f64::from_le_bytes(b.try_into().unwrap_or_default()))
            .unwrap_or(0.0);
        if id == 1 {
            return value >= 0.5;
        }
        pos += 12;
    }
    false
}
