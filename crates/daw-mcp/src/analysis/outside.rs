//! Checking songs that use other companies' plug-ins.
//!
//! A check never loads one of them inside the app, where a crash would end the
//! session and a hang would block it. The host hands over an
//! [`OutsideRenderer`] instead, which renders in a process of its own. A
//! render that needs no such plug-in stays where it always was.
//!
//! A plug-in that fails is left out and the rest of the song is measured
//! without it. The report then lists it under `not_measured`, and is marked
//! partial, so an incomplete check never reads as a clean one.
use super::{
    ExportConfig, ExportError, ExportOptions, ExportSummary, Path, Project, Serialize, Value,
    export_project_to_wav_with_options, export_tracks_to_wav, json,
};
use daw_core::{ClapPluginConfig, MASTER_BUS_ID, Track};
use daw_engine::ClapHostError;
use daw_engine::clap_host::ClapPluginRole;
use daw_engine::export::{RenderOmission, audible_dependency_ids, master_render_dependency_ids};
use serde::Deserialize;

/// What one render of a check listens to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tap {
    Master,
    /// One source track, whatever its mute and solo say.
    Track(u64),
    /// A group or return, with the mutes and solos of the mix.
    Bus(u64),
}

impl Tap {
    /// The isolated signal of `track`.
    #[must_use]
    pub fn of(track: &Track) -> Self {
        if track.is_group() || track.is_return() {
            Self::Bus(track.id)
        } else {
            Self::Track(track.id)
        }
    }
}

/// Renders a tap of a song with other companies' plug-ins, away from the app.
pub trait OutsideRenderer: Send + Sync {
    /// Writes `path`. A plug-in that could not be opened, crashed or hung
    /// comes back as [`ExportError::Clap`] with its track and ID, and
    /// cancelling as [`ExportError::Cancelled`].
    fn render(
        &self,
        project: &Project,
        path: &Path,
        config: ExportConfig,
        options: ExportOptions<'_>,
        tap: Tap,
    ) -> Result<ExportSummary, ExportError>;
}

/// The render itself, in whichever process calls it.
pub fn render_in_process(
    project: &Project,
    path: &Path,
    config: ExportConfig,
    options: ExportOptions<'_>,
    tap: Tap,
) -> Result<ExportSummary, ExportError> {
    match tap {
        Tap::Master => export_project_to_wav_with_options(project, path, config, options),
        Tap::Track(id) => export_tracks_to_wav(project, path, config, options, &[id]),
        Tap::Bus(id) => {
            daw_engine::export_diagnostic_tracks_to_wav(project, path, config, options, &[id])
        }
    }
}

fn is_outside(cfg: &ClapPluginConfig) -> bool {
    !cfg.bypassed && !daw_engine::clap_host::is_builtin_bundle(Path::new(&cfg.bundle_path))
}

/// The plug-ins of other companies that run on `track`. Bypassed ones and
/// those of a frozen track are never loaded.
fn on_track(track: &Track) -> impl Iterator<Item = &ClapPluginConfig> {
    track
        .clap_instrument
        .iter()
        .chain(&track.clap_effects)
        .filter(|cfg| !track.is_frozen() && is_outside(cfg))
}

fn on_master(project: &Project) -> impl Iterator<Item = &ClapPluginConfig> {
    project.master_effects.iter().filter(|cfg| is_outside(cfg))
}

/// Every running plug-in of another company, as (place, plug-in).
pub(super) fn all(project: &Project) -> impl Iterator<Item = (&str, &ClapPluginConfig)> {
    project
        .tracks
        .iter()
        .flat_map(|track| on_track(track).map(|cfg| (track.name.as_str(), cfg)))
        .chain(on_master(project).map(|cfg| ("the master", cfg)))
}

/// Running plug-ins of other companies with active automation: track, slot,
/// plug-in and the automated parameters.
pub(super) fn automated(
    project: &Project,
) -> Vec<(u64, ClapPluginRole, &ClapPluginConfig, Vec<u32>)> {
    let master = project.master_effects.iter().enumerate().map(|(i, cfg)| {
        (
            MASTER_BUS_ID,
            ClapPluginRole::Effect(i as u8),
            cfg,
            &project.master_param_automation,
        )
    });
    let tracks = project.tracks.iter().flat_map(|track| {
        let effects = track.clap_effects.iter().enumerate();
        track
            .clap_instrument
            .iter()
            .map(|cfg| (ClapPluginRole::Instrument, cfg))
            .chain(effects.map(|(i, cfg)| (ClapPluginRole::Effect(i as u8), cfg)))
            .map(|(role, cfg)| (track.id, role, cfg, &track.param_automation))
    });
    tracks
        .chain(master)
        .filter(|(_, _, cfg, _)| cfg.uid != 0 && is_outside(cfg))
        .filter_map(|(track, role, cfg, lanes)| {
            let lanes: Vec<_> = lanes
                .iter()
                .filter(|lane| lane.plugin_uid == cfg.uid && lane.lane.is_active())
                .map(|lane| lane.param_id)
                .collect();
            (!lanes.is_empty()).then_some((track, role, cfg, lanes))
        })
        .collect()
}

/// The tracks that a render of `tap` plays, upstream sources included.
fn sources(project: &Project, tap: Tap) -> Vec<u64> {
    match tap {
        Tap::Master => master_render_dependency_ids(project),
        Tap::Track(id) | Tap::Bus(id) => audible_dependency_ids(project, &[id]),
    }
}

/// Whether rendering `tap` loads a plug-in of another company.
pub(super) fn needed(project: &Project, tap: Tap) -> bool {
    (tap == Tap::Master && on_master(project).next().is_some())
        || sources(project, tap)
            .iter()
            .filter_map(|id| project.track(*id))
            .any(|track| on_track(track).next().is_some())
}

/// If only the inserts come from files, their silence does not prove that
/// a plug-in failed: the recording or stock instrument can be quiet there.
/// Check the *same* stem before those inserts, without touching the session.
/// An outside instrument has no equivalent dry performance for this test.
pub(super) fn silent_without_outside_inserts(
    project: &Project,
    id: u64,
    measure: impl FnOnce(&Project) -> Option<ExportSummary>,
) -> bool {
    let Some(track) = project.track(id) else {
        return false;
    };
    if track.clap_instrument.as_ref().is_some_and(is_outside)
        || !track.clap_effects.iter().any(is_outside)
    {
        return false;
    }
    let mut dry = project.clone();
    let Some(track) = dry.track_mut(id) else {
        return false;
    };
    for effect in &mut track.clap_effects {
        if is_outside(effect) {
            effect.bypassed = true;
        }
    }
    measure(&dry).is_some_and(|s| s.peak_amplitude < super::SILENCE_PEAK_THRESHOLD)
}

pub(super) fn name(cfg: &ClapPluginConfig) -> &str {
    match cfg.plugin_name.as_str() {
        "" => &cfg.plugin_id,
        name => name,
    }
}

/// A track (or the master) that a check could not measure as it sounds.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct NotMeasured {
    /// The master bus under [`MASTER_BUS_ID`].
    pub track_id: u64,
    pub track: String,
    pub plugin_id: String,
    pub plugin: String,
    /// One sentence for the musician.
    pub message: String,
    /// What the plug-in host reported.
    pub reason: String,
    /// The levels of the whole mix lack this track or plug-in.
    pub missing_from_mix: bool,
}

/// How a plug-in let a render down.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    DidNotOpen,
    Stopped,
    Timing,
    Silent,
}

/// What a check could not measure so far, and why.
#[derive(Clone, Default)]
pub(super) struct Gaps(pub Vec<NotMeasured>);

impl Gaps {
    fn add(&mut self, project: &Project, id: u64, plugin: &str, fault: Fault, reason: String) {
        if self
            .0
            .iter()
            .any(|gap| gap.track_id == id && gap.plugin_id == plugin)
        {
            return;
        }
        let track = project.track(id);
        let place = match track {
            Some(track) => track.name.clone(),
            None => "Master".to_owned(),
        };
        let cfg = match track {
            Some(track) => on_track(track).find(|cfg| cfg.plugin_id == plugin),
            None => on_master(project).find(|cfg| cfg.plugin_id == plugin),
        };
        let plugin_name = cfg.map_or(plugin, name).to_owned();
        let what = match fault {
            Fault::DidNotOpen => format!("{plugin_name} didn't open for the check."),
            Fault::Stopped => format!("{plugin_name} stopped working during the check."),
            Fault::Timing => format!("{plugin_name} changed its delay during the check."),
            // Any of them can be the silent one.
            Fault::Silent => {
                let mut names: Vec<_> = track.into_iter().flat_map(on_track).map(name).collect();
                names.dedup();
                let names = match names.as_slice() {
                    [first @ .., last] if !first.is_empty() => {
                        format!("{} and {last}", first.join(", "))
                    }
                    _ => plugin_name.clone(),
                };
                format!(
                    "it came out silent. Check the settings, licence and sound files of {names}."
                )
            }
        };
        self.0.push(NotMeasured {
            message: format!("{place} wasn't measured: {what}"),
            track_id: id,
            track: place,
            plugin_id: plugin.to_owned(),
            plugin: plugin_name,
            reason,
            missing_from_mix: false,
        });
    }

    /// Takes note of `err` when a plug-in of another company caused it.
    pub fn note(&mut self, project: &Project, err: &ExportError) -> bool {
        let ExportError::Clap {
            track_id,
            plugin_id,
            source,
        } = err
        else {
            return false;
        };
        let outside = match project.track(*track_id) {
            Some(track) => on_track(track).any(|cfg| &cfg.plugin_id == plugin_id),
            None => on_master(project).any(|cfg| &cfg.plugin_id == plugin_id),
        };
        if outside {
            let fault = match source {
                ClapHostError::ProcessingFailed(_) => Fault::Stopped,
                _ => Fault::DidNotOpen,
            };
            self.add(project, *track_id, plugin_id, fault, source.to_string());
        }
        outside
    }

    /// Blames every outside plug-in on `id` for a failure that names none.
    fn blame(&mut self, project: &Project, id: u64, err: &ExportError) {
        let fault = match err {
            ExportError::LatencyChanged => Fault::Timing,
            _ => Fault::Stopped,
        };
        let plugins: Vec<_> = match project.track(id) {
            Some(track) => on_track(track).map(|cfg| cfg.plugin_id.clone()).collect(),
            None => on_master(project)
                .map(|cfg| cfg.plugin_id.clone())
                .collect(),
        };
        for plugin in plugins {
            self.add(project, id, &plugin, fault, err.to_string());
        }
    }

    /// A track that should sound but rendered silent through an outside
    /// plug-in: unlicensed and unloaded instruments do that without an error.
    pub fn silent(&mut self, project: &Project, track: &Track) -> Option<String> {
        let plugin = on_track(track).next()?.plugin_id.clone();
        let reason = "The track has notes or audio here but rendered silent".to_owned();
        self.add(project, track.id, &plugin, Fault::Silent, reason);
        // The mix was rendered with the same silence.
        for gap in self.0.iter_mut().filter(|gap| gap.track_id == track.id) {
            gap.missing_from_mix = true;
        }
        self.blocks(project, track)
    }

    /// The failure that keeps `tap` from being measured as it sounds.
    fn why(&self, project: &Project, tap: Tap) -> Option<&NotMeasured> {
        if self.0.is_empty() {
            return None;
        }
        let sources = sources(project, tap);
        self.0.iter().find(|gap| sources.contains(&gap.track_id))
    }

    /// Whether something `track` plays already failed.
    pub fn touch(&self, project: &Project, track: &Track) -> bool {
        self.why(project, Tap::of(track)).is_some()
    }

    /// Why `track` can't be measured, if something it plays already failed.
    /// A track that only depends on the failed one gets its own line.
    pub fn blocks(&mut self, project: &Project, track: &Track) -> Option<String> {
        let tap = Tap::of(track);
        let link = match tap {
            Tap::Bus(_) => "plays into it",
            _ => "controls its sound",
        };
        let gap = self.why(project, tap)?;
        if let Some(own) = self.0.iter().find(|gap| gap.track_id == track.id) {
            return Some(own.message.clone());
        }
        let message = format!(
            "{} wasn't measured either: {} {link}.",
            track.name, gap.track
        );
        let own = NotMeasured {
            track_id: track.id,
            track: track.name.clone(),
            message: message.clone(),
            missing_from_mix: false,
            ..gap.clone()
        };
        self.0.push(own);
        Some(message)
    }

    pub fn incomplete_mix(&self) -> bool {
        self.0.iter().any(|gap| gap.missing_from_mix)
    }

    /// The song with everything that failed left out of the mix: a source
    /// track as a whole, since its unprocessed sound would be misleading, and
    /// only the plug-in on a bus or the master, since the rest plays through.
    fn without(&self, project: &Project) -> Project {
        let mut rest = project.clone();
        let bypass = |cfg: &mut ClapPluginConfig, plugin: &str| {
            if is_outside(cfg) && cfg.plugin_id == plugin {
                cfg.bypassed = true;
            }
        };
        for gap in &self.0 {
            match rest.track_mut(gap.track_id) {
                Some(track) if track.is_group() || track.is_return() => {
                    for cfg in &mut track.clap_effects {
                        bypass(cfg, &gap.plugin_id);
                    }
                }
                Some(track) => track.muted = true,
                None => {
                    for cfg in &mut rest.master_effects {
                        bypass(cfg, &gap.plugin_id);
                    }
                }
            }
        }
        rest
    }

    /// Renders the mix, leaving out one failing plug-in after the other.
    pub fn render_master(
        &mut self,
        renderer: &dyn OutsideRenderer,
        project: &Project,
        path: &Path,
        config: ExportConfig,
        options: ExportOptions<'_>,
    ) -> Result<ExportSummary, ExportError> {
        let result = loop {
            let known = self.0.len();
            let rest = self.without(project);
            let result = if needed(&rest, Tap::Master) {
                renderer.render(&rest, path, config, options, Tap::Master)
            } else {
                render_in_process(&rest, path, config, options, Tap::Master)
            };
            let err = match result {
                Ok(summary) => break Ok(summary),
                Err(err) => err,
            };
            if matches!(
                err,
                ExportError::Cancelled
                    | ExportError::MissingMedia(_)
                    | ExportError::MissingPluginMedia { .. }
            ) {
                break Err(err);
            }
            if !self.note(project, &err) {
                self.find_culprit(renderer, &rest, path, config, options, &err)?;
            }
            // Nothing new to leave out: the failure isn't a plug-in's.
            if self.0.len() == known {
                break Err(err);
            }
        };
        for gap in &mut self.0 {
            gap.missing_from_mix = true;
        }
        result
    }

    /// The mix failed without naming a plug-in. Play each track and bus that
    /// has one alone, and blame those that fail. When none does, only the
    /// plug-ins on the master are left.
    fn find_culprit(
        &mut self,
        renderer: &dyn OutsideRenderer,
        project: &Project,
        path: &Path,
        config: ExportConfig,
        options: ExportOptions<'_>,
        err: &ExportError,
    ) -> Result<(), ExportError> {
        let known = self.0.len();
        for id in sources(project, Tap::Master) {
            let Some(track) = project.track(id).filter(|t| on_track(t).next().is_some()) else {
                continue;
            };
            let tap = Tap::of(track);
            // Something upstream of this bus already explains its failure.
            if self.why(project, tap).is_some() {
                continue;
            }
            let trial = path.with_extension("trial.wav");
            let result = renderer.render(project, &trial, config, options, tap);
            let _ = std::fs::remove_file(&trial);
            match result {
                Err(ExportError::Cancelled) => return Err(ExportError::Cancelled),
                Err(ExportError::EmptyRange) | Ok(_) => {}
                Err(trial) if self.note(project, &trial) => {}
                Err(trial) => self.blame(project, id, &trial),
            }
        }
        if self.0.len() == known {
            self.blame(project, MASTER_BUS_ID, err);
        }
        Ok(())
    }

    /// Keeps what a finished stem render says about the plug-ins it used.
    pub fn learn(
        &mut self,
        project: &Project,
        tap: Tap,
        result: &Result<ExportSummary, ExportError>,
    ) {
        let (Err(err), Tap::Track(id) | Tap::Bus(id)) = (result, tap) else {
            return;
        };
        if !self.note(project, err)
            && matches!(err, ExportError::LatencyChanged | ExportError::Io(_))
        {
            self.blame(project, id, err);
        }
    }

    /// The mix omissions these failures add to the report.
    pub fn omissions(&self) -> impl Iterator<Item = RenderOmission> {
        self.0
            .iter()
            .filter(|gap| gap.missing_from_mix)
            .map(|gap| RenderOmission::Plugin {
                track_id: gap.track_id,
                plugin_id: gap.plugin_id.clone(),
                reason: gap.message.clone(),
            })
    }

    pub fn report(&self) -> Value {
        self.0
            .iter()
            .map(|gap| {
                json!({
                    "track_id": (gap.track_id != MASTER_BUS_ID).then_some(gap.track_id),
                    "track": gap.track, "plugin_id": gap.plugin_id, "plugin": gap.plugin,
                    "message": gap.message, "reason": gap.reason,
                    "missing_from_mix": gap.missing_from_mix,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Fails like a worker that died or a plug-in that moved its latency:
    /// without a name. Remembers what it was asked to render.
    #[derive(Default)]
    struct Nameless(Mutex<Vec<(Tap, Vec<String>)>>);
    impl OutsideRenderer for Nameless {
        fn render(
            &self,
            project: &Project,
            _: &Path,
            _: ExportConfig,
            _: ExportOptions<'_>,
            tap: Tap,
        ) -> Result<ExportSummary, ExportError> {
            let mut ids: Vec<_> = sources(project, tap)
                .iter()
                .filter_map(|id| project.track(*id))
                .flat_map(on_track)
                .map(|cfg| cfg.plugin_id.clone())
                .collect();
            if tap == Tap::Master {
                ids.extend(on_master(project).map(|cfg| cfg.plugin_id.clone()));
            }
            self.0.lock().unwrap().push((tap, ids.clone()));
            let has = |id: &str| ids.iter().any(|other| other == id);
            if has("cancel") {
                Err(ExportError::Cancelled)
            } else if has("dies") {
                Err(std::io::Error::other("gone").into())
            } else if has("moves") {
                Err(ExportError::LatencyChanged)
            } else {
                Ok(ExportSummary {
                    frames_written: 1,
                    duration_secs: 1.,
                    peak_amplitude: 0.5,
                    latency_capped: false,
                    omissions: vec![],
                })
            }
        }
    }

    fn plugin(id: &str) -> ClapPluginConfig {
        ClapPluginConfig {
            bundle_path: "/theirs.clap".into(),
            plugin_id: id.into(),
            plugin_name: id.to_uppercase(),
            ..Default::default()
        }
    }

    fn song(tracks: &[&str], master: &[&str]) -> Project {
        let mut p = Project::default();
        p.tracks.clear();
        for id in tracks {
            let track = p.add_track(format!("Track {id}")).unwrap();
            p.track_mut(track).unwrap().clap_effects.push(plugin(id));
        }
        p.master_effects.extend(master.iter().map(|id| plugin(id)));
        p
    }

    fn master(p: &Project) -> (Gaps, Nameless, Result<ExportSummary, ExportError>) {
        let (mut gaps, renderer) = (Gaps::default(), Nameless::default());
        let result = gaps.render_master(
            &renderer,
            p,
            Path::new("unused.wav"),
            ExportConfig::default(),
            ExportOptions::default(),
        );
        (gaps, renderer, result)
    }

    #[test]
    fn a_failure_without_a_name_is_traced_to_its_track_or_the_master() {
        let p = song(&["fine", "dies", "moves"], &["fine"]);
        let (gaps, renderer, result) = master(&p);
        assert!(result.is_ok());
        let messages: Vec<_> = gaps.0.iter().map(|gap| gap.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Track dies wasn't measured: DIES stopped working during the check.",
                "Track moves wasn't measured: MOVES changed its delay during the check.",
            ]
        );
        assert!(gaps.incomplete_mix());
        // The final mix holds everything else, the master's plug-in included.
        let calls = renderer.0.into_inner().unwrap();
        assert_eq!(
            calls.last().unwrap(),
            &(Tap::Master, vec!["fine".to_owned(), "fine".to_owned()])
        );

        let (gaps, _, result) = master(&song(&["fine"], &["moves"]));
        assert!(result.is_ok());
        assert_eq!(gaps.0.len(), 1);
        assert_eq!(
            gaps.0[0].message,
            "Master wasn't measured: MOVES changed its delay during the check."
        );
        assert!(gaps.report()[0]["track_id"].is_null());
    }

    #[test]
    fn cancelling_blames_nobody() {
        let (gaps, renderer, result) = master(&song(&["dies", "cancel"], &[]));
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert!(gaps.0.is_empty());
        assert_eq!(renderer.0.into_inner().unwrap().len(), 1);
    }

    #[test]
    fn only_plugins_that_run_count() {
        let mut p = song(&["a", "b"], &[]);
        p.tracks[1].muted = true;
        let (a, b) = (p.tracks[0].id, p.tracks[1].id);
        assert!(needed(&p, Tap::Master) && needed(&p, Tap::Track(b)));
        p.tracks[0].clap_effects[0].bypassed = true;
        assert!(!needed(&p, Tap::Master) && !needed(&p, Tap::Track(a)));
        assert_eq!(all(&p).count(), 1);
    }
}
