#![allow(clippy::unwrap_used)]
use daw_core::{Command, MidiControlKind, Project, Waveform};
use daw_engine::AudioEngine;
fn pitch_hz(same_tick: bool) -> f32 {
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.loop_region.enabled = false;
    let t = p.add_track("Synth").unwrap();
    let c = p.add_clip(t, "12-semitone bend", 0, 3840).unwrap();
    let tr = p.track_mut(t).unwrap();
    tr.patch.waveform = Waveform::Sine;
    tr.filter.enabled = false;
    // RPN 0 = pitch bend sensitivity. Select MSB/LSB, then data = 12 semitones.
    for (i, (cc, value)) in [(101, 0), (100, 0), (6, 12)].into_iter().enumerate() {
        p.add_control_point(
            t,
            c,
            MidiControlKind::ControlChange(cc),
            if same_tick { 0 } else { i as u64 },
            value,
        )
        .unwrap();
    }
    p.add_control_point(t, c, MidiControlKind::PitchBend, 36, 8191)
        .unwrap();
    p.add_note(t, c, 69, 100, 48, 2880).unwrap();
    let (mut e, mut io) = AudioEngine::from_project(48000, &p);
    io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
    let mut audio = vec![0f32; 32000 * 2];
    e.render_interleaved_f32(&mut audio, 2);
    let left: Vec<f32> = audio
        .as_chunks::<2>()
        .0
        .iter()
        .skip(6000)
        .take(24000)
        .map(|p| p[0])
        .collect();
    left.windows(2)
        .filter(|v| v[0] <= 0.0 && v[1] > 0.0)
        .count() as f32
        * 2.
}
#[test]
fn same_tick_rpn_setup_sounds_like_standard_sequence_of_select_then_data() {
    let sequential = pitch_hz(false);
    let simultaneous = pitch_hz(true);
    assert!(
        (sequential - 880.).abs() < 4.,
        "control setup did not bend A4 an octave"
    );
    assert!(
        (simultaneous - sequential).abs() < 4.,
        "sorting data entry ahead of its selectors plays a two-semitone rather than a twelve-semitone bend"
    );
}
