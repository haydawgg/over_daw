use daw_core::ClapPluginConfig;
use daw_engine::DiscoveredClapPlugin;
use daw_transcribe::{InstrumentChoice, InstrumentRole};

/// Minimum score for an automatic match. Only a role-specific hit (a known
/// synth/sampler for the role, or a drum plug-in for drums) clears it; a
/// plug-in that merely *is* an instrument, or only gets the generic
/// sample-player boost, does not — otherwise the only installed instrument
/// would be assigned to every track whatever it sounds like.
const MIN_MATCH_SCORE: i32 = 50;

/// Picks the best matching installed third-party CLAP instrument for a detected `InstrumentRole`
/// and GM program, preferring real third-party synths/samplers over built-ins when available.
#[must_use]
pub(crate) fn match_installed_clap(
    role: InstrumentRole,
    gm_program: u8,
    discovered: &[DiscoveredClapPlugin],
) -> Option<InstrumentChoice> {
    let mut best: Option<(i32, &DiscoveredClapPlugin)> = None;

    for plugin in discovered.iter().filter(|p| p.is_instrument) {
        if daw_engine::clap_host::is_builtin_bundle(&plugin.path) {
            continue;
        }
        let name = plugin.name.to_ascii_lowercase();
        let desc = plugin
            .description
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let feats: Vec<String> = plugin
            .features
            .iter()
            .map(|f| f.to_ascii_lowercase())
            .collect();
        let has_feat = |needle: &str| feats.iter().any(|f| f == needle);
        let words: Vec<&str> = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .chain(desc.split(|c: char| !c.is_ascii_alphanumeric()))
            .filter(|w| !w.is_empty())
            .collect();
        // Short tokens ("ep", "fm") only count as whole words: a substring
        // test would match "deep", "step", "chfm"... and mis-assign plug-ins.
        let text_has = |needle: &str| {
            if needle.len() <= 3 && !needle.contains(' ') && !needle.contains('-') {
                words.contains(&needle)
            } else {
                name.contains(needle) || desc.contains(needle)
            }
        };

        let mut score: i32 = 1; // baseline for any third-party instrument

        if role.is_drum() {
            if has_feat("drum") || has_feat("drum-machine") || text_has("drum") || text_has("kick")
            {
                score += 100;
            } else {
                continue; // never route drums to a melodic synth!
            }
        } else {
            if has_feat("drum")
                || has_feat("drum-machine")
                || text_has("kick")
                || text_has("drumtraqs")
            {
                continue; // never route melodic parts to a drum machine!
            }
            match role {
                InstrumentRole::ElectricPiano | InstrumentRole::BrightKeys => {
                    if text_has("dexed")
                        || text_has("fm")
                        || text_has("six sines")
                        || text_has("dx7")
                    {
                        score += 80;
                    } else if text_has("piano") || text_has("keys") || text_has("ep") {
                        score += 70;
                    }
                }
                InstrumentRole::AcousticPiano
                | InstrumentRole::AcousticGuitar
                | InstrumentRole::CleanElectricGuitar => {
                    if has_feat("sampler")
                        || text_has("floe")
                        || text_has("shortcircuit")
                        || text_has("piano")
                        || text_has("guitar")
                    {
                        score += 85;
                    } else if text_has("dexed") || text_has("six sines") {
                        score += 40;
                    }
                }
                InstrumentRole::Sub808Bass
                | InstrumentRole::SynthBass
                | InstrumentRole::WarmElectricBass => {
                    if text_has("vital")
                        || text_has("surge")
                        || text_has("tyrell")
                        || text_has("charlatan")
                        || text_has("odin")
                    {
                        score += 75;
                    } else if text_has("ob-x") {
                        score += 55;
                    }
                }
                InstrumentRole::StringsPad | InstrumentRole::VocalHarmony => {
                    if text_has("ob-x")
                        || text_has("surge")
                        || text_has("vital")
                        || text_has("zebralette")
                        || text_has("floe")
                    {
                        score += 80;
                    }
                }
                InstrumentRole::SynthLead
                | InstrumentRole::SynthPluck
                | InstrumentRole::DistortedGuitar
                | InstrumentRole::OrganBrass
                | InstrumentRole::LeadVocal
                    if text_has("surge")
                        || text_has("vital")
                        || text_has("odin")
                        || text_has("ob-x")
                        || text_has("zebralette") =>
                {
                    score += 75;
                }
                _ => {}
            }
            // Extra boost for orchestral/acoustic GM programs when a sample library player is installed.
            if matches!(gm_program, 0..=15 | 24..=35 | 40..=79)
                && (has_feat("sampler")
                    || text_has("floe")
                    || text_has("sfizz")
                    || text_has("decent"))
            {
                score += 25;
            }
        }

        if score >= MIN_MATCH_SCORE && best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, plugin));
        }
    }

    best.map(|(_, plugin)| {
        InstrumentChoice::Clap(ClapPluginConfig {
            bundle_path: plugin.path.to_string_lossy().into_owned(),
            plugin_id: plugin.id.clone(),
            plugin_name: plugin.name.clone(),
            ..Default::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn plugin(name: &str, id: &str, features: &[&str]) -> DiscoveredClapPlugin {
        DiscoveredClapPlugin {
            path: PathBuf::from(format!("/plugins/{name}.clap")),
            id: id.to_owned(),
            name: name.to_owned(),
            vendor: None,
            version: None,
            description: None,
            features: features.iter().map(|f| (*f).to_owned()).collect(),
            is_instrument: true,
            is_effect: false,
            has_sidechain: false,
        }
    }

    fn matched_name(choice: Option<InstrumentChoice>) -> Option<String> {
        match choice {
            Some(InstrumentChoice::Clap(cfg)) => Some(cfg.plugin_name),
            _ => None,
        }
    }

    #[test]
    fn electric_piano_prefers_an_fm_synth() {
        let discovered = vec![
            plugin("Surge XT", "org.surge-xt", &["instrument"]),
            plugin("Dexed", "com.dgithub.dexed", &["instrument"]),
        ];
        let matched = match_installed_clap(InstrumentRole::ElectricPiano, 4, &discovered);
        assert_eq!(matched_name(matched).as_deref(), Some("Dexed"));
    }

    #[test]
    fn drums_never_match_a_melodic_synth() {
        let discovered = vec![plugin("Surge XT", "org.surge-xt", &["instrument"])];
        assert!(match_installed_clap(InstrumentRole::AcousticKit, 0, &discovered).is_none());
        let discovered = vec![
            plugin("Surge XT", "org.surge-xt", &["instrument"]),
            plugin("ChowKick", "org.chow.kick", &["drum"]),
        ];
        let matched = match_installed_clap(InstrumentRole::Electronic808Kit, 0, &discovered);
        assert_eq!(matched_name(matched).as_deref(), Some("ChowKick"));
    }

    #[test]
    fn an_unrelated_lone_instrument_is_not_auto_assigned() {
        // The only installed instrument is a generic one with no evidence
        // it suits the role: no match (the caller falls back to GM/built-in).
        let discovered = vec![plugin("Mystery Box", "com.example.box", &["instrument"])];
        for role in [
            InstrumentRole::AcousticPiano,
            InstrumentRole::SynthBass,
            InstrumentRole::StringsPad,
            InstrumentRole::SynthLead,
        ] {
            assert!(
                match_installed_clap(role, 0, &discovered).is_none(),
                "{role:?}"
            );
        }
        // A sampler alone (generic boost) is not enough either for a role
        // it has no specific evidence for.
        let discovered = vec![plugin(
            "Some Sampler",
            "com.example.s",
            &["instrument", "sampler"],
        )];
        assert!(match_installed_clap(InstrumentRole::SynthBass, 38, &discovered).is_none());
        // Substrings of short tokens do not count ("Deep" is not "EP").
        let discovered = vec![plugin("Deep Space", "com.example.deep", &["instrument"])];
        assert!(match_installed_clap(InstrumentRole::ElectricPiano, 4, &discovered).is_none());
        let discovered = vec![plugin("Retro EP", "com.example.ep", &["instrument"])];
        assert_eq!(
            matched_name(match_installed_clap(
                InstrumentRole::ElectricPiano,
                4,
                &discovered
            ))
            .as_deref(),
            Some("Retro EP")
        );
    }

    #[test]
    fn bass_never_matches_a_drum_machine() {
        let discovered = vec![plugin("ChowKick", "org.chow.kick", &["drum"])];
        assert!(match_installed_clap(InstrumentRole::Sub808Bass, 38, &discovered).is_none());
    }
}
