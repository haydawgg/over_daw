//! Opt-in compatibility check. Loads trusted third-party bundles in process.

#![allow(clippy::unwrap_used)]
use daw_engine::clap_host::{ClapPluginRole, LoadedClapPlugin, scan_clap_plugins_in};
use std::{path::PathBuf, thread::sleep, time::Duration};

fn main() {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .expect("directory of trusted CLAP bundles"),
    );
    let mut tested = 0;
    for p in scan_clap_plugins_in(&[dir]) {
        if !(p.is_instrument || p.is_effect) || !p.path.is_file() {
            continue;
        }
        println!("{} {} instrument={}", p.name, p.id, p.is_instrument);
        let role = if p.is_instrument {
            ClapPluginRole::Instrument
        } else {
            ClapPluginRole::Effect(0)
        };
        let load = |state: Option<&[u8]>| {
            LoadedClapPlugin::load_from_path(&p.path, &p.id, &p.name, role, 48000, 128, state)
                .unwrap()
        };
        let (mut plugin, mut node) = load(None);
        if plugin.has_editor() {
            plugin.open_editor("OverDAW compatibility check").unwrap();
            for _ in 0..30 {
                plugin.poll_main_thread();
                plugin.poll_editor();
                sleep(Duration::from_millis(16));
            }
            plugin.close_editor();
            println!("floating editor opened and closed");
        } else {
            println!("no floating editor");
        }
        let param = plugin
            .list_params()
            .into_iter()
            .find(|v| !v.is_readonly && !v.is_stepped && v.max_value > v.min_value)
            .unwrap();
        let target = if param.value > (param.min_value + param.max_value) * 0.5 {
            0.35
        } else {
            0.65
        };
        node.queue_param_value(
            param.id,
            param.min_value + target * (param.max_value - param.min_value),
        );
        if p.is_instrument {
            node.queue_note_on(0, 60, 100, None, Some(1));
        }
        let mut peak = 0f32;
        for block in 0..200 {
            let input: [f32; 128] = std::array::from_fn(|i| {
                if p.is_instrument {
                    0.
                } else {
                    0.1 * ((block * 128 + i) as f32 * 0.06).sin()
                }
            });
            let (mut l, mut r) = ([0.; 128], [0.; 128]);
            node.process_block(&input, &input, &mut l, &mut r, 128, None);
            for v in l.into_iter().chain(r) {
                assert!(v.is_finite());
                peak = peak.max(v.abs());
            }
            if block == 120 {
                node.queue_note_off(0, 60, None, Some(1));
            }
        }
        assert!(peak > 0.00001);
        let read = |plugin: &mut LoadedClapPlugin| {
            plugin
                .list_params()
                .into_iter()
                .find(|v| v.id == param.id)
                .unwrap()
                .value
        };
        let value = read(&mut plugin);
        assert_ne!(value, param.value);
        let state = plugin.save_state().unwrap();
        plugin.deactivate_node(node);
        drop(plugin);
        let (mut restored, node) = load(Some(&state));
        let actual = read(&mut restored);
        println!(
            "peak={peak} {} {} -> {value} restored={actual} bytes={}",
            param.name,
            param.value,
            state.len()
        );
        assert!((value - actual).abs() < 1e-5 * (param.max_value - param.min_value));
        restored.deactivate_node(node);
        tested += 1;
    }
    assert!(tested > 0);
}
