#![allow(clippy::unwrap_used)]
#[cfg(target_os = "linux")]
#[test]
fn isolated_external_clap_changes_bank_when_a_program_is_sent() {
    use daw_core::{ClapPluginConfig, MidiControlKind, Project};
    use daw_engine::{ExportConfig, WavFormat, export_project_to_wav};
    let dir = tempfile::tempdir().unwrap();
    let sf = dir.path().join("two-banks.sf2");
    std::fs::write(&sf, include_bytes!("fixtures/two-banks.sf2")).unwrap();
    const NAME: &str = "isolated_external_clap_changes_bank_when_a_program_is_sent";
    let exe = std::env::current_exe().unwrap();
    let Some(ext) = std::env::var_os("OVERDAW_TEST_PROGRAM_CHANGE_CLAP") else {
        let library = exe
            .ancestors()
            .map(|p| p.join("examples/libclap_test_entry.so"))
            .find(|f| f.is_file())
            .expect("build -p daw-engine --example clap_test_entry");
        let bundle = dir.path().join("fixture.clap");
        std::fs::copy(library, &bundle).unwrap();
        let status = std::process::Command::new(exe)
            .args(["--exact", NAME, "--nocapture"])
            .env("CLAP_PATH", dir.path())
            .env("OVERDAW_TEST_PROGRAM_CHANGE_CLAP", bundle)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "isolated render must retain the instrument program"
        );
        return;
    };
    let ext = ext.to_string_lossy().into_owned();
    let mut p = Project::default();
    p.tracks.clear();
    p.transport.loop_region.enabled = false;
    p.transport.bpm = 120.;
    let t = p.add_track("GM").unwrap();
    let c = p.add_clip(t, "Banks", 0, 1200).unwrap();
    for (tick, kind, val) in [
        (0, MidiControlKind::ControlChange(0), 0),
        (0, MidiControlKind::ProgramChange, 0),
        (96, MidiControlKind::ControlChange(0), 1),
        (288, MidiControlKind::ProgramChange, 0),
    ] {
        p.add_control_point_with_channel(t, c, kind, tick, val, Some(2))
            .unwrap();
    }
    for tick in [144, 336] {
        p.add_note_with_channel(t, c, 60, 100, tick, 96, Some(2))
            .unwrap();
    }
    let peak_windows = |isolated| {
        let mut song = p.clone();
        song.track_mut(t).unwrap().clap_instrument = Some(ClapPluginConfig {
            bundle_path: ext.clone(),
            plugin_id: daw_plugins::GM_PLAYER_ID.into(),
            plugin_name: "GM Player".to_owned(),
            state_blob: daw_plugins::pack_gm_state(&sf.to_string_lossy(), 0, false, 0, 0., 0., 0.)
                .into(),
            isolated,
            ..Default::default()
        });
        let dest = dir.path().join(if isolated {
            "isolated.wav"
        } else {
            "local.wav"
        });
        let config = ExportConfig {
            format: WavFormat::Float32,
            sample_rate: 48_000,
            tail_secs: 0.,
            ..Default::default()
        };
        export_project_to_wav(&song, &dest, config).unwrap();
        let v: Vec<f32> = hound::WavReader::open(&dest)
            .unwrap()
            .into_samples::<f32>()
            .map(Result::unwrap)
            .collect();
        let peak = |a: usize, b: usize| {
            v[a * 50..b * 50]
                .iter()
                .copied()
                .map(f32::abs)
                .fold(0., f32::max)
        };
        (peak(184, 220), peak(376, 412))
    };
    let local = peak_windows(false);
    let child = peak_windows(true);
    eprintln!("external in-process {local:?}, same external isolated {child:?}");
    assert!(
        local.0 > 0.001 && local.1 > local.0 * 4.0,
        "reference control lost bank change: {local:?}"
    );
    assert!(
        child.1 > child.0 * 4.0,
        "isolated plug-in never received the second program change: {child:?}"
    );
}
