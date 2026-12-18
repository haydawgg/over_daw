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
