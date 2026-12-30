#![allow(clippy::unwrap_used)]

use daw_core::{MidiControlKind, Project};
use daw_engine::{ExportConfig, WavFormat, export_project_to_wav};

#[test]
fn cut_does_not_leave_the_synth_ringing() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.bpm = 120.;
    let t = p.add_track("Keys").unwrap();
    let c = p.add_clip(t, "Keys", 0, 11520).unwrap();
    p.add_note(t, c, 60, 100, 0, 960).unwrap();
    let cc = MidiControlKind::ControlChange(64);
    p.add_control_point(t, c, cc, 480, 127).unwrap();
    p.add_control_point(t, c, cc, 4000, 0).unwrap();
    p.add_section(0, "A");
    let b = p.add_section(3840, "B");
    p.add_section(7680, "C");
    assert!(p.delete_section(b));
    let mut fixed = p.clone();
    let release = fixed.add_clip(t, "Release", 3840, 1).unwrap();
    fixed.add_control_point(t, release, cc, 0, 0).unwrap();
    let peak = |project: &Project, name: &str| {
        let path = dir.path().join(name);
        let cfg = ExportConfig {
            sample_rate: 16000,
            format: WavFormat::Pcm16,
            tail_secs: 0.,
            dither: false,
            range: daw_engine::ExportRange::FullSong,
            ..Default::default()
        };
        export_project_to_wav(project, &path, cfg).unwrap();
        let mut wav = hound::WavReader::open(path).unwrap();
        assert!(wav.duration() >= 64000);
        wav.samples::<i16>()
            .skip(3 * 16000 * 2)
            .take(16000 * 2)
            .map(|v| v.unwrap().unsigned_abs())
            .max()
            .unwrap()
    };
    let reference = peak(&fixed, "control.wav");
    let actual = peak(&p, "cut.wav");
    assert!(
        actual <= reference + 1,
        "peak in seconds 3 to 4 was {actual}, control was {reference}"
    );
}
