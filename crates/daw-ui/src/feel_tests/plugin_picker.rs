//! Search installed effect metadata at each actual contextual insertion surface.
use super::*;
use daw_core::MASTER_BUS_ID;
use daw_engine::DiscoveredClapPlugin;

fn fake_effect(index: usize, name: &str, vendor: &str, format: &str) -> DiscoveredClapPlugin {
    DiscoveredClapPlugin {
        path: format!("/test/{index}.{format}").into(),
        id: format!("test.effect.{index}"),
        name: name.into(),
        vendor: Some(vendor.into()),
        version: None,
        description: None,
        features: vec!["eq".into()],
        is_effect: true,
        is_instrument: false,
        has_sidechain: false,
    }
}

#[test]
fn contextual_effect_search_and_target_with_large_catalog() {
    for target in ["mixer", "devices", "master", "inspector"] {
        let mut w = Window::new(2220., 1300.);
        let first = w.app.project.tracks[0].id;
        let return_id = w.app.project.add_return_track("Return Probe").unwrap();
        let wanted = fake_effect(101, "Precision EQ", "Acme", "vst3");
        let wrong = fake_effect(102, "Precision EQ", "Other", "clap");
        let mut catalog: Vec<_> = (0..100)
            .map(|i| fake_effect(i, &format!("Catalog {i:03}"), "Stock", "clap"))
            .collect();
        catalog.push(wrong.clone());
        catalog.push(wanted.clone());
        w.app.clap.discovered = catalog;
        w.app.samples.favorite_plugins = vec![wanted.id.clone()];
        w.app.samples.recent_plugins = vec![wrong.id.clone()];

        w.app.selected_track_id = Some(return_id);
        w.app.bottom_tab = BottomTab::Devices;
        let opener = match target {
            "mixer" => {
                w.view(true);
                "+ FX Return Probe"
            }
            "inspector" => {
                w.view(true);
                w.settle();
                w.click_at(w.find("+ FX Return Probe").center());
                w.settle();
                w.click_at(w.find("Browse in Inspector…").center());
                "Add Insert Effect…"
            }
            "master" => {
                w.app.selected_track_id = Some(MASTER_BUS_ID);
                "+ Add FX"
            }
            _ => "+ Add FX",
        };
        w.settle();
        let before = w.app.project.clone();
        w.app.edits.reset(&before, false);
        let recent_before = w.app.samples.recent_plugins.clone();
        w.click_at(w.find(opener).center());
        w.settle();
        assert!(
            w.nodes.iter().any(|(name, _, _)| name == "FAVORITES"),
            "{target}"
        );
        assert!(
            w.nodes.iter().any(|(name, _, _)| name == "RECENT"),
            "{target}"
        );
        w.step(vec![egui::Event::Text("acme vst3 eq".into())]);
        w.settle();
        w.find("Precision EQ · Acme [VST3]");
        assert!(
            !w.nodes
                .iter()
                .any(|(name, _, _)| name == "Precision EQ · Other [CLAP]")
        );
        w.step(key_stroke(egui::Key::Escape));
        w.settle();
        assert_eq!(w.app.project, before, "{target}: Escape mutates nothing");
        assert_eq!(w.app.samples.recent_plugins, recent_before);
        assert_eq!(w.app.edits.undo_len(), 0);

        w.click_at(w.find(opener).center());
        w.settle();
        assert!(
            w.nodes.iter().any(|(name, _, _)| name == "RECENT"),
            "{target}: fresh search"
        );
        w.step(vec![egui::Event::Text("acme vst3 eq".into())]);
        w.settle();
        w.click_at(w.find("Precision EQ · Acme [VST3]").center());
        w.settle();

        let effects = if target == "master" {
            &w.app.project.master_effects
        } else {
            &w.app.project.track(return_id).unwrap().clap_effects
        };
        assert_eq!(effects.len(), 1, "{target}");
        assert_eq!(effects[0].plugin_id, wanted.id);
        assert_eq!(effects[0].bundle_path, wanted.path.to_string_lossy());
        assert_eq!(w.app.project.track(first), before.track(first));
        assert_eq!(w.app.samples.recent_plugins.first(), Some(&wanted.id));
        assert_eq!(w.app.edits.undo_len(), 1, "{target}: one insertion step");
        w.app.perform_undo(w.time);
        w.settle();
        assert_eq!(w.app.project, before, "{target}: undo restores project");
    }
}
