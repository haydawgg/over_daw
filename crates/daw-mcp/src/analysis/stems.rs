//! Bounded, explicit diagnostic pages. No project edits or persistent render
//! cache: a page always describes the actual project passed to this bounce.
use super::{MAX_STEM_ANALYSIS_TRACKS, Map, Project, Value};
use daw_core::Track;
use std::borrow::Cow;

pub(super) struct Settings {
    scope: String,
    ids: Option<Vec<u64>>,
    pub offset: usize,
    pub limit: usize,
    pub full_graph: bool,
}

impl Settings {
    pub(super) fn parse(
        project: &Project,
        args: &Map<String, Value>,
        enabled: bool,
    ) -> Result<Self, String> {
        let scope = args.get("stem_scope").map_or(Ok("auto"), |v| {
            v.as_str()
                .filter(|s| matches!(*s, "auto" | "tracks" | "buses"))
                .ok_or("stem_scope must be auto, tracks or buses")
        })?;
        let number = |key: &str, default, min, max| {
            args.get(key).map_or(Ok(default), |v| {
                v.as_u64()
                    .filter(|v| (min..=max).contains(v))
                    .map(|v| v as usize)
                    .ok_or_else(|| format!("{key} must be {min}..{max}"))
            })
        };
        let offset = number("stem_offset", 0, 0, daw_core::MAX_TRACKS as u64)?;
        let limit = number(
            "stem_limit",
            MAX_STEM_ANALYSIS_TRACKS,
            1,
            MAX_STEM_ANALYSIS_TRACKS as u64,
        )?;
        let ids = args
            .get("stem_track_ids")
            .map(|v| {
                let items = v
                    .as_array()
                    .filter(|items| !items.is_empty() && items.len() <= daw_core::MAX_TRACKS)
                    .ok_or("stem_track_ids must contain 1..128 distinct track IDs")?;
                let mut ids = Vec::new();
                for item in items {
                    let id = item
                        .as_u64()
                        .ok_or("stem_track_ids requires numeric track IDs")?;
                    let t = project.track(id).filter(|t| !t.is_vca()).ok_or_else(|| {
                        format!("stem_track_ids: {id} is not a source, group or return track")
                    })?;
                    let bus = t.is_group() || t.is_return();
                    if (scope == "tracks" && bus) || (scope == "buses" && !bus) {
                        return Err(format!(
                            "stem_track_ids: {id} does not match stem_scope {scope}"
                        ));
                    }
                    if ids.contains(&id) {
                        return Err(format!("stem_track_ids: duplicate track ID {id}"));
                    }
                    ids.push(id);
                }
                Ok::<_, String>(ids)
            })
            .transpose()?;
        if !enabled && (ids.is_some() || scope != "auto" || offset != 0) {
            return Err("stem selection requires analyze_tracks:true".into());
        }
        let source_count = project
            .tracks
            .iter()
            .filter(|t| !t.is_group() && !t.is_return() && !t.is_vca())
            .count();
        let bus_count = project
            .tracks
            .iter()
            .filter(|t| {
                (t.is_group() || t.is_return())
                    && t.output_bus.is_none()
                    && t.hardware_output.is_none()
            })
            .count();
        let auto_buses = scope == "auto"
            && source_count > MAX_STEM_ANALYSIS_TRACKS
            && bus_count > 0
            && buses_carry_every_source(project);
        let scope_count = ids.as_ref().map_or_else(
            || {
                if scope == "buses" || auto_buses {
                    bus_count
                } else {
                    source_count
                }
            },
            Vec::len,
        );
        if enabled
            && ((scope_count > 0 && offset >= scope_count) || (scope_count == 0 && offset > 0))
        {
            return Err(format!(
                "stem_offset {offset} exceeds this scope's {scope_count} eligible IDs"
            ));
        }
        let full_graph = args
            .get("stem_render_mode")
            .map_or(Ok(false), |v| match v.as_str() {
                Some("auto") => Ok(false),
                Some("full_graph") => Ok(true),
                _ => Err("stem_render_mode must be auto or full_graph"),
            })?;
        Ok(Self {
            scope: scope.to_owned(),
            ids,
            offset,
            limit,
            full_graph,
        })
    }

    /// Keep the existing audible-first source order. IDs in the response
    /// make it possible to explicitly select subsequent pages even when
    /// tracks are reordered or edited between two independent calls.
    pub(super) fn plan<'a>(
        &self,
        project: &'a Project,
        sources: &[&'a Track],
    ) -> (&'static str, Vec<&'a Track>) {
        if let Some(ids) = &self.ids {
            return (
                "selected",
                ids.iter().filter_map(|id| project.track(*id)).collect(),
            );
        }
        let buses = top_level_buses(project);
        if self.scope == "buses"
            || (self.scope == "auto"
                && sources.len() > MAX_STEM_ANALYSIS_TRACKS
                && !buses.is_empty()
                && buses_carry_every_source(project))
        {
            ("buses", buses)
        } else {
            ("tracks", sources.to_vec())
        }
    }
}

fn top_level_buses(project: &Project) -> Vec<&Track> {
    project
        .tracks
        .iter()
        .map(|t| &**t)
        .filter(|t| {
            (t.is_group() || t.is_return()) && t.output_bus.is_none() && t.hardware_output.is_none()
        })
        .collect()
}

/// Whether measuring the top-level buses hears every audible source track.
fn buses_carry_every_source(project: &Project) -> bool {
    let mut sources = project
        .tracks
        .iter()
        .filter(|t| !t.is_group() && !t.is_return() && !t.is_vca() && !t.muted)
        .peekable();
    sources.peek().is_some() && sources.all(|t| plays_through_bus(project, t))
}

/// Whether `source`'s own output runs into a top-level bus. A send does not
/// count: a return carries its reverb, not the track.
pub(super) fn plays_through_bus(project: &Project, source: &Track) -> bool {
    let mut bus = source.output_bus.and_then(|id| project.track(id));
    // Groups can nest; a damaged project could route one into itself.
    for _ in 0..daw_core::MAX_TRACKS {
        match bus {
            Some(t) if t.output_bus.is_some() => {
                bus = t.output_bus.and_then(|id| project.track(id));
            }
            Some(t) => return t.hardware_output.is_none(),
            None => return false,
        }
    }
    false
}

/// For simple independent built-in sources, keeping every unrelated
/// instrument row in the engine makes repeated offline stem passes
/// unnecessarily expensive. Retain *all* bus/return rows and the complete
/// native dependency closure. Do not rebase ticks, skip prefix frames, change
/// plugins or coalesce tracks. Fall back to the existing full graph for
/// complex modulation, effects, external devices, solo/VCA or automatic
/// plugin-tail calculations. This optimization applies only to internal
/// diagnostic files, never a Master bounce or a user-facing stem export.
pub(super) fn render_project(
    project: &Project,
    track: u64,
    full_graph: bool,
    auto_plugin_tail: bool,
) -> Cow<'_, Project> {
    if full_graph
        || auto_plugin_tail
        || project.tracks.len() <= MAX_STEM_ANALYSIS_TRACKS
        || project
            .tracks
            .iter()
            .any(|t| t.solo || t.is_vca() || t.vca.is_some())
    {
        return Cow::Borrowed(project);
    }
    let dependencies = daw_engine::export::audible_dependency_ids(project, &[track]);
    let supported = dependencies.iter().all(|id| {
        project.track(*id).is_some_and(|t| {
            t.modulators.is_empty()
                && t.note_fx.is_empty()
                && t.midi_output_port.is_none()
                && t.clap_effects.iter().all(|p| p.bypassed)
                && (t.is_frozen()
                    || t.clap_instrument.as_ref().is_none_or(|p| {
                        p.bypassed
                            || (p.plugin_id == daw_plugins::SAMPLER_ID
                                && daw_engine::clap_host::is_builtin_bundle(std::path::Path::new(
                                    &p.bundle_path,
                                )))
                    }))
        })
    });
    if !supported {
        return Cow::Borrowed(project);
    }
    let mut smaller = project.clone();
    smaller
        .tracks
        .retain(|t| t.is_group() || t.is_return() || dependencies.contains(&t.id));
    if smaller.tracks.len() == project.tracks.len() {
        Cow::Borrowed(project)
    } else {
        Cow::Owned(smaller)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_engine::{ExportConfig, ExportOptions, ExportRange, WavFormat, export_tracks_to_wav};

    #[test]
    fn reduced_independent_stems_preserve_prefix_audio_and_bus_sums() {
        let mut p = Project::demo_4bar();
        p.tracks.clear();
        p.transport.bpm = 111.0;
        let bus = p.add_group_track("A").unwrap();
        let a = p.add_track("Bass").unwrap();
        let b = p.add_track("Answer").unwrap();
        let c = p.add_track("Sample").unwrap();
        for id in [a, b, c] {
            assert!(p.set_output_bus(id, Some(bus)));
            let clip = p
                .add_clip(id, "Entry crossing the window", 0, 7680)
                .unwrap();
            for (start, note) in [(3500, 60), (4200, 64), (5900, 67)] {
                p.add_note(id, clip, note, 87, start, 960).unwrap();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("Perc.wav");
        let tone: Vec<_> = (0..9600)
            .map(|i| {
                let t = i as f32 / 48000.;
                0.2 * (t * 131. * std::f32::consts::TAU).sin() * (-t * 14.).exp()
            })
            .collect();
        crate::test_support::write_test_stereo_wav(&wav, 48000, &tone, &tone);
        let state = daw_engine::sample_refs::pack_sampler_ref_state(
            &[],
            &daw_engine::sample_refs::SampleRef::whole(wav.to_string_lossy().into_owned()),
            None,
        );
        let (mut cfg, _) =
            crate::plugins::resolve_plugin_mount("sampler", &[], Some(true)).unwrap();
        cfg.state_blob =
            crate::plugins::update_builtin_state_blob(&cfg.plugin_id, &state, &[(5, 1.)])
                .unwrap()
                .into();
        p.track_mut(c).unwrap().clap_instrument = Some(cfg);
        for i in 0..18 {
            let id = p.add_track(format!("Unrelated {i}")).unwrap();
            let clip = p.add_clip(id, "Unrelated notes", 0, 7680).unwrap();
            p.add_note(id, clip, 52 + i, 92, 0, 5000).unwrap();
        }
        p.tempo_points.push(daw_core::TempoPoint {
            tick: 3400,
            bpm: 137.,
        });
        p.transport.loop_region.start_tick = 3840;
        p.transport.loop_region.end_tick = 7680;
        let config = ExportConfig {
            range: ExportRange::LoopRegion,
            format: WavFormat::Float32,
            tail_secs: 0.15,
            ..Default::default()
        };
        for id in [a, c, bus] {
            let full = dir.path().join(format!("full-{id}.wav"));
            let reduced = dir.path().join(format!("reduced-{id}.wav"));
            let subset = render_project(&p, id, false, false);
            assert!(subset.tracks.len() < p.tracks.len());
            export_tracks_to_wav(&p, &full, config, ExportOptions::default(), &[id]).unwrap();
            export_tracks_to_wav(&subset, &reduced, config, ExportOptions::default(), &[id])
                .unwrap();
            assert_eq!(
                std::fs::read(full).unwrap(),
                std::fs::read(reduced).unwrap(),
                "tap {id} lost exact DSP prefix"
            );
        }
        // Complex device/tail/solo configurations keep the old full graph.
        assert!(matches!(
            render_project(&p, a, true, false),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            render_project(&p, a, false, true),
            Cow::Borrowed(_)
        ));
        let (effect, _) = crate::plugins::resolve_plugin_mount("delay", &[], Some(false)).unwrap();
        p.track_mut(a).unwrap().clap_effects.push(effect);
        assert!(matches!(
            render_project(&p, a, false, false),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            render_project(&p, bus, false, false),
            Cow::Borrowed(_)
        ));
        p.track_mut(a).unwrap().solo = true;
        assert!(matches!(
            render_project(&p, c, false, false),
            Cow::Borrowed(_)
        ));
    }
}
