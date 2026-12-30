//! A Linux isolation host must use the *processed* effect to size an automatic bounce tail.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use daw_core::{AutomationLane, ClapPluginConfig, ParamLane, Project};
use daw_engine::{ExportConfig, ExportRange, WavFormat, export_project_to_wav};
use daw_plugins::host_api::delay::{FEEDBACK, MIX, SYNC, TIME};

#[test]
fn automated_isolated_delay_keeps_its_last_echo() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let exe = std::env::current_exe().unwrap();
    let Some(bundle) = std::env::var_os("OVERDAW_TEST_RENDER_TAIL_CLAP") else {
        let fixture = exe
            .ancestors()
            .map(|p| p.join("examples/libclap_test_entry.so"))
            .find(|f| f.is_file())
            .expect("build -p daw-engine --example clap_test_entry");
        let bundle = root.join("fixture.clap");
        std::fs::copy(fixture, &bundle).unwrap();
        assert!(
            std::process::Command::new(exe)
                .args([
                    "--exact",
                    "automated_isolated_delay_keeps_its_last_echo",
                    "--nocapture"
                ])
                .env("CLAP_PATH", root)
                .env("OVERDAW_TEST_RENDER_TAIL_CLAP", &bundle)
                .status()
                .unwrap()
                .success()
        );
        return;
    };
    const RATE: u32 = 24_000;
    let frames = RATE as usize * 2;
    let path = root.join("drop.wav");
    let mut pulse = vec![0.; frames * 2];
    pulse[(frames - 600) * 2..(frames - 600 + 20) * 2].fill(0.3);
    daw_engine::audio_input::write_recording_wav(&path, RATE, &pulse).unwrap();
    let mut song = Project::default();
    song.tracks.clear();
    song.transport.bpm = 120.;
    let track = song.add_track("Drop").unwrap();
    song.add_audio_clip(track, "Last beat", path.to_string_lossy(), 0, 3840)
        .unwrap();
    let t = song.track_mut(track).unwrap();
    t.clap_effects.push(ClapPluginConfig {
        bundle_path: bundle.to_string_lossy().into_owned(),
        plugin_id: daw_plugins::DELAY_ID.into(),
        state_blob: daw_plugins::preset_state(
            daw_plugins::DELAY_ID,
            &[(TIME, 400.), (FEEDBACK, 0.), (MIX, 0.), (SYNC, 0.)],
        )
        .unwrap()
        .into(),
        ..Default::default()
    });
    let mut lane = AutomationLane::default();
    lane.insert_point(0, 0.);
    lane.insert_point(3360, 0.);
    lane.insert_point(3500, 1.);
    t.param_automation.push(ParamLane {
        plugin_uid: 0,
        slot: 1,
        param_id: MIX,
        name: "Mix".into(),
        min: 0.,
        max: 1.,
        stepped: false,
        lane,
    });
    let render = |song: &Project, auto_plugin_tail: bool, tail_secs: f32| {
        let wav = root.join("render.wav");
        export_project_to_wav(
            song,
            &wav,
            ExportConfig {
                sample_rate: RATE,
                format: WavFormat::Float32,
                range: ExportRange::FullSong,
                auto_plugin_tail,
                tail_secs,
                ..Default::default()
            },
        )
        .unwrap();
        let out: Vec<f32> = hound::WavReader::open(&wav)
            .unwrap()
            .into_samples()
            .map(Result::unwrap)
            .collect();
        std::fs::remove_file(wav).unwrap();
        out
    };
    let mut reference = None;
    for isolated in [false, true] {
        song.tracks[0].clap_effects[0].isolated = isolated;
        song.tracks[0].param_automation[0].lane.enabled = false;
        assert_eq!(
            render(&song, true, 0.).len(),
            frames * 2,
            "dry delay must not add padding"
        );
        song.tracks[0].param_automation[0].lane.enabled = true;
        let manual = render(&song, false, 0.7);
        let auto = render(&song, true, 0.);
        let last = manual.iter().rposition(|s| s.abs() > 0.001).unwrap();
        assert!(
            last > 2 * (frames + 8000),
            "manual padding must capture the delayed drop"
        );
        assert!(
            auto.len() > last,
            "isolated={isolated}: auto tail cut off the delayed drop at frame {}/{}",
            auto.len() / 2,
            last / 2
        );
        assert_eq!(auto, manual[..auto.len()]);
        if let Some(local) = &reference {
            assert_eq!(&auto, local, "helper and local renders differ");
        } else {
            reference = Some(auto);
        }
    }
}
