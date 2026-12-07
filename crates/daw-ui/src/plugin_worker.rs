use daw_core::Project;
use daw_engine::{DiscoveredClapPlugin, ExportConfig, ExportError, ExportOptions, ExportSummary};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize, Serialize)]
struct Render {
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
    #[serde(default)]
    track_id: Option<u64>,
}

#[derive(Deserialize, Serialize)]
enum RenderResult {
    Finished(ExportSummary),
    Missing(Vec<daw_engine::MissingMedia>),
    Failed(String),
}

fn child(mode: &str, input: &Path, output: &Path) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let status = command.arg(mode).arg(input).arg(output).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Plugin worker exited with {status}"
        )))
    }
}

pub fn run_requested() -> Option<io::Result<()>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next()?;
    if mode != "--scan-clap" && mode != "--render-wav" {
        return None;
    }
    Some((|| {
        let input = PathBuf::from(
            args.next()
                .ok_or_else(|| io::Error::other("Missing worker input"))?,
        );
        let output = args
            .next()
            .ok_or_else(|| io::Error::other("Missing worker output"))?;
        let bytes = if mode == "--scan-clap" {
            serde_json::to_vec(&daw_engine::clap_host::scan_clap_plugins_in(&[input]))?
        } else {
            let job: Render = serde_json::from_reader(fs::File::open(input)?)?;
            let options = ExportOptions {
                overwrite: job.overwrite,
                allow_missing_media: job.allow_missing_media,
                project_path: job.origin.as_deref(),
            };
            let rendered = match job.track_id {
                Some(id) => daw_engine::export_tracks_to_wav(
                    &job.project, &job.path, job.config, options, &[id],
                ),
                None => daw_engine::export_project_to_wav_with_options(
                    &job.project, &job.path, job.config, options,
                ),
            };
            let result = match rendered {
                Ok(summary) => RenderResult::Finished(summary),
                Err(ExportError::MissingMedia(paths)) => RenderResult::Missing(paths),
                Err(error) => RenderResult::Failed(error.to_string()),
            };
            serde_json::to_vec(&result)?
        };
        fs::write(output, bytes)
    })())
}

pub fn export(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    overwrite: bool,
    allow_missing_media: bool,
) -> Result<ExportSummary, ExportError> {
    run_render(Render {
        project,
        path,
        origin,
        config,
        overwrite,
        allow_missing_media,
        track_id: None,
    })
}

pub fn render_track(
    project: Project,
    path: PathBuf,
    origin: Option<PathBuf>,
    config: ExportConfig,
    track_id: u64,
) -> Result<ExportSummary, ExportError> {
    run_render(Render {
        project,
        path,
        origin,
        config,
        // The caller reserved this unique path before starting the worker.
        overwrite: true,
        allow_missing_media: false,
        track_id: Some(track_id),
    })
}

fn run_render(job: Render) -> Result<ExportSummary, ExportError> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("render.json");
    let output = dir.path().join("result.json");
    serde_json::to_writer(fs::File::create(&input)?, &job).map_err(io::Error::other)?;
    child("--render-wav", &input, &output)?;
    match serde_json::from_reader(fs::File::open(output)?).map_err(io::Error::other)? {
        RenderResult::Finished(summary) => Ok(summary),
        RenderResult::Missing(paths) => Err(ExportError::MissingMedia(paths)),
        RenderResult::Failed(message) => Err(ExportError::Io(io::Error::other(message))),
    }
}

pub fn scan() -> Vec<DiscoveredClapPlugin> {
    // Built-ins are our own code, so they are listed in-process instead of in a scan worker.
    let mut plugins = daw_engine::clap_host::builtin_clap_plugins();
    let Ok(dir) = tempfile::tempdir() else {
        return plugins;
    };
    let output = dir.path().join("plugins.json");
    let blacklist = crate::app_settings::data_dir().map(|dir| dir.join("clap-scan-failures.json"));
    let mut failed: BTreeMap<PathBuf, std::time::SystemTime> = blacklist
        .as_ref()
        .and_then(|p| fs::File::open(p).ok())
        .and_then(|f| serde_json::from_reader(f).ok())
        .unwrap_or_default();
    for path in daw_engine::clap_host::clap_bundle_paths(&daw_engine::default_clap_search_paths()) {
        let Ok(modified) = fs::metadata(&path).and_then(|m| m.modified()) else {
            continue;
        };
        if failed.get(&path) == Some(&modified) {
            continue;
        }
        if child("--scan-clap", &path, &output).is_err() {
            failed.insert(path, modified);
        } else if let Ok(entries) = fs::File::open(&output).and_then(|f| {
            serde_json::from_reader::<_, Vec<DiscoveredClapPlugin>>(f).map_err(io::Error::other)
        }) {
            failed.remove(&path);
            plugins.extend(entries);
        }
    }
    if let Some(path) = blacklist
        && let Some(dir) = path.parent()
        && fs::create_dir_all(dir).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&failed)
    {
        let _ = daw_core::file_io::write_atomically(&path, &bytes, true);
    }
    plugins
}
