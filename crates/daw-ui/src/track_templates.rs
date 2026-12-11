//! Track templates on disk: `*.overdaw-track.json` files in the per-user
//! `Track Templates` folder (see [`daw_core::TrackTemplate`]).

use std::path::{Path, PathBuf};

use daw_core::TrackTemplate;

/// File-name suffix of a saved track template.
pub(crate) const TEMPLATE_SUFFIX: &str = ".overdaw-track.json";

/// Largest template file accepted (plug-in state blobs can be big, but a
/// template is never a media file).
const MAX_TEMPLATE_BYTES: u64 = 64 * 1024 * 1024;

/// One saved template: display name and file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemplateEntry {
    pub name: String,
    pub path: PathBuf,
}

/// `%LOCALAPPDATA%\OverDAW\Track Templates` (platform equivalent elsewhere).
pub(crate) fn templates_dir() -> Option<PathBuf> {
    Some(crate::app_settings::data_dir()?.join("Track Templates"))
}

/// Saved templates in `dir`, sorted by name (case-insensitive). A missing
/// folder is simply an empty list.
pub(crate) fn list_templates(dir: &Path) -> Vec<TemplateEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut templates: Vec<TemplateEntry> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path
                .file_name()?
                .to_str()?
                .strip_suffix(TEMPLATE_SUFFIX)?
                .to_owned();
            (!name.is_empty() && path.is_file()).then_some(TemplateEntry { name, path })
        })
        .collect();
    templates.sort_by_key(|entry| entry.name.to_lowercase());
    templates
}

/// A file-system-safe template name derived from a track name.
fn safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .take(60)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim();
    if safe.is_empty() {
        "Track".to_owned()
    } else {
        safe.to_owned()
    }
}

/// Writes `template` into `dir` named after its track, never overwriting
/// an existing template (`Name 2`, `Name 3`, … on collisions). Returns the
/// written file.
pub(crate) fn save_template(dir: &Path, template: &TrackTemplate) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let json = template
        .to_json_pretty()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let base = safe_name(&template.track.name);
    for n in 1..=999_u32 {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base} {n}")
        };
        let path = dir.join(format!("{name}{TEMPLATE_SUFFIX}"));
        match daw_core::file_io::write_atomically(&path, json.as_bytes(), false) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("too many templates named “{base}”"),
    ))
}

/// Reads and parses a template file (size-capped).
pub(crate) fn load_template(path: &Path) -> Result<TrackTemplate, String> {
    let len = std::fs::metadata(path)
        .map_err(|err| err.to_string())?
        .len();
    if len > MAX_TEMPLATE_BYTES {
        return Err(format!(
            "the file is {} MB; templates are at most {} MB",
            len / (1024 * 1024),
            MAX_TEMPLATE_BYTES / (1024 * 1024)
        ));
    }
    let json = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    TrackTemplate::from_json(&json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_and_load_round_trip_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let project = daw_core::Project::demo_4bar();
        let mut template = project.track_template(project.tracks[0].id).unwrap();
        template.track.name = "Lead: Bright/Wide".to_owned();

        let first = save_template(dir.path(), &template).unwrap();
        let second = save_template(dir.path(), &template).unwrap();
        assert_ne!(first, second, "a second save never overwrites the first");

        let listed = list_templates(dir.path());
        let names: Vec<&str> = listed.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["Lead_ Bright_Wide", "Lead_ Bright_Wide 2"]);
        assert_eq!(load_template(&listed[0].path).unwrap(), template);

        std::fs::write(dir.path().join("notes.txt"), b"ignored").unwrap();
        assert_eq!(
            list_templates(dir.path()).len(),
            2,
            "only template files listed"
        );
        assert!(list_templates(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn corrupt_template_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("Bad{TEMPLATE_SUFFIX}"));
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(load_template(&path).is_err());
    }
}

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn app_adds_template_below_selection_and_rejects_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = crate::DawApp::new();
        let source = app.project.tracks[0].id;
        app.project.track_mut(source).unwrap().name = "Pad".to_owned();
        let template = app.project.track_template(source).unwrap();
        let path = save_template(dir.path(), &template).unwrap();

        app.selected_track_id = Some(source);
        let before = app.project.tracks.len();
        assert!(app.add_track_from_template(&path, 0.0));
        assert_eq!(app.project.tracks.len(), before + 1);
        let added = app.selected_track_id.expect("new track selected");
        assert_ne!(added, source);
        assert_eq!(
            app.project.tracks[1].id, added,
            "placed below the selection"
        );
        assert_eq!(app.project.track(added).unwrap().name, "Pad");
        assert!(app.project.track(added).unwrap().clips.is_empty());

        let bad = dir.path().join(format!("Bad{TEMPLATE_SUFFIX}"));
        std::fs::write(&bad, b"{").unwrap();
        let snapshot = app.project.clone();
        assert!(!app.add_track_from_template(&bad, 0.0));
        assert_eq!(app.project, snapshot, "a bad file changes nothing");
    }
}
