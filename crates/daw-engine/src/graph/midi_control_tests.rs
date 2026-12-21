//! MIDI Learn on the audio thread: mapped CCs move the mixer within one
//! callback, with no UI frame in between and without allocating.

use super::*;
use assert_no_alloc::assert_no_alloc;
use daw_core::{
    MidiControlEntry, MidiControlResult, MidiControlSource, MidiControlTable, MidiControlTarget,
    MidiLearnSourceKind,
};

fn cc_entry(cc: u8, target: MidiControlTarget) -> MidiControlEntry {
    MidiControlEntry {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(cc),
        },
        target,
        min: 0.0,
        max: 1.0,
        invert: false,
        baseline: f32::NAN,
    }
}

fn first_track() -> u64 {
    Project::demo_4bar().tracks[0].id
}

fn engine_with(entries: &[MidiControlEntry]) -> (AudioEngine, EngineChannels, u64) {
    let project = Project::demo_4bar();
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut table = MidiControlTable::new(3);
    for entry in entries {
        assert!(table.push(*entry));
    }
    channels
        .cmd_tx
        .push(Command::SetMidiControlTable(table))
        .unwrap();
    render(&mut engine);
    (engine, channels, track)
}

fn cc(channels: &mut EngineChannels, cc: u8, value: u8) {
    channels.midi_in_txs[0]
        .push(TaggedMidiEvent {
            port_index: 0,
            channel: 0,
            event: LiveMidiEvent::ControlChange { cc, value },
        })
        .unwrap();
}

/// One audio callback. Nothing on it may allocate.
fn render(engine: &mut AudioEngine) {
    let mut out = [0.0_f32; 256 * 2];
    assert_no_alloc(|| engine.render_interleaved_f32(&mut out, 2));
}

fn feedback(channels: &mut EngineChannels) -> Vec<MidiControlFeedback> {
    std::iter::from_fn(|| channels.midi_control_rx.pop().ok()).collect()
}

#[test]
fn mapped_cc_moves_the_fader_on_the_next_callback_with_no_ui_frame() {
    let track = first_track();
    let (mut engine, mut channels, _) = engine_with(&[cc_entry(
        7,
        MidiControlTarget::TrackVolume { track_id: track },
    )]);
    // The UI is "busy": nothing drains or answers anything between the CC
    // arriving and the callback that applies it.
    for value in [0_u8, 64, 127] {
        cc(&mut channels, 7, value);
        render(&mut engine);
        let volume = engine.mixer.find_slot_mut(track).unwrap().volume;
        assert!(
            (volume - f32::from(value) / 127.0 * 1.5).abs() < 1e-5,
            "{value}: {volume}"
        );
    }
    let reports = feedback(&mut channels);
    assert_eq!(reports.len(), 3, "one report per CC for the UI to catch up");
    assert!(matches!(
        reports[2],
        MidiControlFeedback::Applied {
            generation: 3,
            result: Some(MidiControlResult::Value(v)),
            ..
        } if (v - 1.5).abs() < 1e-5
    ));
}

#[test]
fn a_cc_sweep_is_audible_before_the_ui_catches_up() {
    let mut project = Project::demo_4bar();
    project.tracks.truncate(1);
    let track = project.tracks[0].id;
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut table = MidiControlTable::new(1);
    table.push(cc_entry(
        7,
        MidiControlTarget::TrackVolume { track_id: track },
    ));
    channels
        .cmd_tx
        .push(Command::SetMidiControlTable(table))
        .unwrap();
    channels.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut out = vec![0.0_f32; 512 * 2];
    let peak = |engine: &mut AudioEngine, out: &mut Vec<f32>| {
        let mut peak = 0.0_f32;
        for _ in 0..40 {
            engine.render_interleaved_f32(out, 2);
            peak = out.iter().fold(peak, |p, s| p.max(s.abs()));
        }
        peak
    };
    assert!(peak(&mut engine, &mut out) > 0.01, "demo track plays");
    cc(&mut channels, 7, 0);
    // A few callbacks for the gain ramp; the UI never runs.
    peak(&mut engine, &mut out);
    assert!(
        peak(&mut engine, &mut out) < 1e-4,
        "fader pulled down by the knob alone"
    );
}

#[test]
fn buttons_toggle_once_per_press_and_mapped_ccs_skip_instruments() {
    let track = first_track();
    let (mut engine, mut channels, _) = engine_with(&[cc_entry(
        20,
        MidiControlTarget::TrackMute { track_id: track },
    )]);
    let muted = |engine: &mut AudioEngine| engine.mixer.find_slot_mut(track).unwrap().muted;
    for (value, expect) in [(127, true), (127, true), (0, true), (100, false)] {
        cc(&mut channels, 20, value);
        render(&mut engine);
        assert_eq!(muted(&mut engine), expect, "after {value}");
    }
    assert_eq!(
        feedback(&mut channels).len(),
        2,
        "only the two presses report"
    );
}

#[test]
fn learn_mode_reports_the_source_and_keeps_it_from_instruments() {
    let (mut engine, mut channels, _) = engine_with(&[]);
    channels
        .cmd_tx
        .push(Command::SetMidiLearnArmed(true))
        .unwrap();
    cc(&mut channels, 21, 90);
    render(&mut engine);
    let source = MidiControlSource {
        channel: 0,
        kind: MidiLearnSourceKind::Cc(21),
    };
    assert_eq!(
        feedback(&mut channels),
        vec![MidiControlFeedback::Learned { source }]
    );
    assert!(!engine.midi_control.learn_armed(), "one capture per arm");
    // Until the UI sends the table with the new mapping, the knob stays held.
    assert!(engine.apply_midi_control(0, 0, LiveMidiEvent::ControlChange { cc: 21, value: 3 }));
    assert!(feedback(&mut channels).is_empty());
}

#[test]
fn controls_the_engine_cannot_apply_stay_with_the_ui_until_the_next_table() {
    let missing = 9_999;
    let (mut engine, mut channels, _) = engine_with(&[
        cc_entry(30, MidiControlTarget::TrackPan { track_id: missing }),
        cc_entry(
            30,
            MidiControlTarget::ClapParam {
                track_id: missing,
                slot: 1,
                param_id: 2,
                bounds: None,
            },
        ),
    ]);
    cc(&mut channels, 30, 64);
    render(&mut engine);
    let reports = feedback(&mut channels);
    assert_eq!(reports.len(), 2);
    assert!(
        reports
            .iter()
            .all(|report| matches!(report, MidiControlFeedback::Applied { result: None, .. }))
    );
    assert!(engine.midi_control.is_deferred(0) && engine.midi_control.is_deferred(1));
}

#[test]
fn master_volume_and_macros_follow_the_knob() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.track_mut(track).unwrap().modulators = vec![daw_core::TrackModulator {
        source: daw_core::ModSource::Macro { value: 0.0 },
        targets: Vec::new(),
    }];
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut table = MidiControlTable::new(1);
    table.push(cc_entry(1, MidiControlTarget::MasterVolume));
    table.push(cc_entry(
        2,
        MidiControlTarget::TrackMacro {
            track_id: track,
            mod_index: 0,
        },
    ));
    channels
        .cmd_tx
        .push(Command::SetMidiControlTable(table))
        .unwrap();
    cc(&mut channels, 1, 0);
    cc(&mut channels, 2, 127);
    render(&mut engine);
    assert_eq!(engine.target_master_gain, 0.0);
    let slot = engine.mixer.find_slot_mut(track).unwrap();
    assert!(matches!(
        slot.modulators[0].map(|m| m.source),
        Some(ModSource::Macro { value }) if (value - 1.0).abs() < 1e-6
    ));
}

#[test]
fn busy_ui_catches_up_to_the_final_surface_fader_without_another_touch() {
    let mut project = Project::demo_4bar();
    let tracks: Vec<_> = (0..8)
        .map(|i| project.add_track(format!("Surface {i}")).unwrap())
        .collect();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut table = MidiControlTable::new(3);
    for (i, id) in tracks.iter().enumerate() {
        assert!(table.push(cc_entry(
            20 + i as u8,
            MidiControlTarget::TrackVolume { track_id: *id }
        )));
    }
    channels
        .cmd_tx
        .push(Command::SetMidiControlTable(table))
        .unwrap();
    render(&mut engine);
    let rounds = 256;
    // Eight independent faders update once per two 256-frame audio callbacks.
    // No overspeed MIDI input: every message is individually accepted by the normal engine,
    // and only the UI is occupied. Across four inputs this is 187.5 CCs/s per port
    // for ~2.73 s. Even the separate 1,024-event-per-port recorder queue
    // would have ample capacity for its 512 messages, plus the final change.
    for round in 0..rounds {
        for i in 0..tracks.len() {
            let port = i % 4;
            channels.midi_in_txs[port]
                .push(TaggedMidiEvent {
                    port_index: port as u8,
                    channel: 0,
                    event: LiveMidiEvent::ControlChange {
                        cc: 20 + i as u8,
                        value: 120 + ((round + i) % 8) as u8,
                    },
                })
                .unwrap();
        }
        render(&mut engine);
        render(&mut engine);
    }
    cc(&mut channels, 20, 0);
    render(&mut engine);
    let heard = engine.mixer.find_slot_mut(tracks[0]).unwrap().volume;
    assert_eq!(heard, 0.0, "audio did consume final move");
    let mut reports = feedback(&mut channels);
    // Let the audio thread catch up after the UI has room; no more MIDI arrives.
    for _ in 0..16 {
        render(&mut engine);
        reports.extend(feedback(&mut channels));
    }
    let reported = reports
        .iter()
        .rev()
        .find_map(|r| match r {
            MidiControlFeedback::Applied {
                target: MidiControlTarget::TrackVolume { track_id },
                result: Some(MidiControlResult::Value(v)),
                ..
            } if *track_id == tracks[0] => Some(*v),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        reported,
        heard,
        "{} reports for {} accepted fader movements; the ring drained, no hardware retrigger",
        reports.len(),
        rounds * tracks.len() + 1
    );
}

#[test]
fn completely_full_feedback_rejects_audio_edits_and_reports_once_after_resume() {
    let track = first_track();
    let (mut engine, mut channels, _) = engine_with(&[
        cc_entry(7, MidiControlTarget::TrackVolume { track_id: track }),
        cc_entry(8, MidiControlTarget::TrackMute { track_id: track }),
    ]);
    // Start with a real, held control: a skipped low must still release its edge.
    cc(&mut channels, 8, 127);
    render(&mut engine);
    assert!(matches!(
        feedback(&mut channels).as_slice(),
        [MidiControlFeedback::Applied {
            result: Some(MidiControlResult::Switch(true)),
            ..
        }]
    ));
    let capacity = engine.midi_control_tx.slots();
    // Fill with real, accepted fader movement in batches below the input limit.
    let mut n = 0;
    while n < capacity {
        let count = (capacity - n).min(48);
        for _ in 0..count {
            cc(&mut channels, 7, 127);
        }
        render(&mut engine);
        n += count;
    }
    assert!(engine.midi_control_tx.is_full());
    assert_eq!(engine.mixer.find_slot_mut(track).unwrap().volume, 1.5);
    assert!(engine.mixer.find_slot_mut(track).unwrap().muted);
    cc(&mut channels, 7, 0);
    cc(&mut channels, 8, 0); // release of the successfully applied press
    cc(&mut channels, 8, 127); // rejected press
    cc(&mut channels, 8, 0); // physical release still clears the latch
    render(&mut engine);
    assert_eq!(engine.mixer.find_slot_mut(track).unwrap().volume, 1.5);
    assert!(engine.mixer.find_slot_mut(track).unwrap().muted);
    assert_eq!(feedback(&mut channels).len(), capacity);
    render(&mut engine); // no MIDI is required for the delayed warning
    assert!(matches!(
        feedback(&mut channels).as_slice(),
        [MidiControlFeedback::Rejected { count: 2, .. }]
    ));
    render(&mut engine);
    assert!(feedback(&mut channels).is_empty());
    cc(&mut channels, 8, 127);
    cc(&mut channels, 8, 127);
    render(&mut engine);
    assert!(!engine.mixer.find_slot_mut(track).unwrap().muted);
    assert!(matches!(
        feedback(&mut channels).as_slice(),
        [MidiControlFeedback::Applied {
            result: Some(MidiControlResult::Switch(false)),
            ..
        }]
    ));
}

#[test]
fn queued_busy_notice_does_not_belong_to_a_replacement_document() {
    let (mut engine, mut channels, _) =
        engine_with(&[cc_entry(7, MidiControlTarget::MasterVolume)]);
    let filler = MidiControlFeedback::Learned {
        source: MidiControlSource {
            channel: 0,
            kind: MidiLearnSourceKind::Cc(7),
        },
    };
    while !engine.midi_control_tx.is_full() {
        engine.midi_control_tx.push(filler).unwrap();
    }
    let event = LiveMidiEvent::ControlChange { cc: 7, value: 0 };
    assert!(
        engine.apply_midi_control(0, 0, event),
        "a refused mapped CC still belongs to MIDI Learn, not an instrument"
    );
    assert_eq!(engine.midi_control_rejected, 1);
    feedback(&mut channels);
    let mut next = MidiControlTable::new(4);
    next.document_generation = 123456;
    channels
        .cmd_tx
        .push(Command::SetMidiControlTable(next))
        .unwrap();
    render(&mut engine);
    assert!(feedback(&mut channels).is_empty());
}

#[test]
fn a_controller_mute_also_silences_the_external_synth() {
    let mut project = Project::demo_4bar();
    let track = project.tracks[0].id;
    project.tracks[0].clips[0].notes.clear();
    let clip = project.tracks[0].clips[0].id;
    project.add_note(track, clip, 64, 100, 0, 7_680).unwrap();
    let (mut engine, mut channels) = AudioEngine::from_project(48_000, &project);
    let mut table = MidiControlTable::new(3);
    assert!(table.push(cc_entry(
        20,
        MidiControlTarget::TrackMute { track_id: track }
    )));
    for command in [
        Command::SetMidiControlTable(table),
        Command::SetTrackMidiOutput {
            track_id: track,
            port_index: Some(2),
            channel: 0,
        },
        Command::SetPlaying(true),
    ] {
        channels.cmd_tx.push(command).unwrap();
    }
    render(&mut engine);
    let sent: Vec<_> = std::iter::from_fn(|| channels.midi_out_rx.pop().ok()).collect();
    assert!(sent.iter().any(|p| p.bytes == [0x90, 64, 100]), "{sent:?}");
    cc(&mut channels, 20, 127);
    for _ in 0..4 {
        render(&mut engine);
    }
    let sent: Vec<_> = std::iter::from_fn(|| channels.midi_out_rx.pop().ok()).collect();
    assert!(
        sent.iter()
            .any(|p| p.port_index == 2 && p.bytes == [0x80, 64, 0]),
        "muting from a controller must release the hardware note: {sent:?}"
    );
}
