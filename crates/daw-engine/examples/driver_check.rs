//! Silent, output-only driver smoke test under a live synth and insert load.
//! No input device, test tone, project file or saved settings are used.

#![allow(clippy::unwrap_used)]
use daw_core::{Command, Project};
use daw_engine::clap_host::{
    BUILTIN_BUNDLE_PATH, ClapPluginRole, ClapTrackCommand, LoadedClapPlugin,
};
use daw_engine::{AudioHost, AudioOutputOptions, MAX_BLOCK_FRAMES};
use std::{path::Path, sync::atomic::Ordering, thread::sleep, time::Duration};

fn main() {
    let seconds = std::env::args()
        .nth(1)
        .map_or(5, |s| s.parse::<u64>().expect("seconds"));
    let mut project = Project::demo_4bar();
    project.master_volume = 0.;
    project.tracks[0].filter.enabled = true;
    let first = project.tracks[0].id;
    while project.tracks.len() < 16 {
        project.duplicate_track(first).unwrap();
    }
    for frames in [64, 128, 256] {
        let mut owners = Vec::new();
        eprintln!("Opening output, {frames} frames requested");
        let (host, mut io) = AudioHost::start_with_options(
            None,
            None,
            AudioOutputOptions {
                sample_rate: Some(48000),
                buffer_size: Some(frames),
            },
            &project,
        )
        .unwrap();
        eprintln!("Mounting inserts");
        let role = ClapPluginRole::Effect(0);
        for track in &project.tracks {
            let (plugin, node) = LoadedClapPlugin::load_from_path(
                Path::new(BUILTIN_BUNDLE_PATH),
                "org.overdaw.compressor",
                "",
                role,
                host.sample_rate,
                MAX_BLOCK_FRAMES,
                None,
            )
            .unwrap();
            owners.push(plugin);
            io.clap_cmd_tx
                .push(ClapTrackCommand::SetNode {
                    track_id: track.id,
                    role,
                    node: Some(node),
                })
                .unwrap();
        }
        io.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        sleep(Duration::from_millis(500));
        let before = io.telemetry.read_and_reset_peaks();
        for plugin in &owners {
            plugin.measure_processing(host.sample_rate);
        }
        sleep(Duration::from_secs(seconds.max(1)));
        let after = io.telemetry.read_and_reset_peaks();
        let processing = owners
            .iter()
            .filter(|p| p.measure_processing(host.sample_rate).frames > 0)
            .count();
        println!(
            "{:?} requested={} actual={}/{} channels={} active_inserts={} rendered={} late={} xruns={} errors={} fallback={:?}",
            host.host_id,
            frames,
            host.sample_rate,
            after.block_frames,
            host.channels,
            processing,
            after.sample_position.saturating_sub(before.sample_position),
            after.overruns.saturating_sub(before.overruns),
            host.xruns.load(Ordering::Relaxed),
            host.error_count.load(Ordering::Relaxed),
            host.fallback_note
        );
        assert!(after.playing && after.sample_position > before.sample_position);
        assert_eq!(after.peak_left.max(after.peak_right), 0.);
        assert_eq!(processing, owners.len());
        drop(host);
        drop(io);
        drop(owners);
    }
}
