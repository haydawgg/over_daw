//! What the command line asks OverDAW to open.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::DawApp;
use crate::project_files::ProjectAction;

/// The song named on the command line, by path alone (which is how a file
/// manager starts the app) or after `--open-project`. `args` leaves out the
/// program itself; a relative path counts from `dir`.
pub(crate) fn song_to_open(
    args: impl IntoIterator<Item = OsString>,
    dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut args = args.into_iter();
    let mut options = true;
    let song = loop {
        let arg = args.next()?;
        if options && arg == "--open-project" {
            break args.next()?;
        }
        if options && arg == "--" {
            options = false;
        } else if !options || !arg.as_encoded_bytes().starts_with(b"-") {
            break arg;
        }
    };
    if song.is_empty() {
        return None;
    }
    Some(dir.map_or_else(|| PathBuf::from(&song), |dir| dir.join(&song)))
}

/// Where the user was when they started the app. An AppImage changes to
/// its own mounted folder (`APPDIR`) first and leaves the original in
/// `OWD`. Programs started from some other AppImage inherit both, so they
/// only count for a program inside that folder.
pub(crate) fn start_dir() -> Option<PathBuf> {
    let folder = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let packaged = folder("APPDIR")
        .zip(std::env::current_exe().ok())
        .is_some_and(|(mounted, program)| program.starts_with(mounted));
    packaged
        .then(|| folder("OWD"))
        .flatten()
        .or_else(|| std::env::current_dir().ok())
}

impl DawApp {
    /// Opens a song named at launch with the normal document loader and its
    /// recovery and media checks. An unanswered recovery prompt goes first.
    pub(crate) fn open_at_launch(&mut self, song: PathBuf, ui_time: f64) {
        let recovering = self
            .files
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.previous().is_some());
        if recovering {
            self.files.open_after_recovery = Some(song);
            return;
        }
        self.request_project_action(ProjectAction::Open(song.clone()), ui_time);
        // The song is what they came for. When it cannot be opened, the start
        // screen still offers the others.
        if self.doc.path.as_deref() == Some(&song) || self.files.pending_action.is_some() {
            self.layout.show_start = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(args: &[&str]) -> Option<String> {
        song_to_open(args.iter().map(OsString::from), Some(Path::new("/music")))
            .map(|path| path.to_string_lossy().replace('\\', "/"))
    }

    #[test]
    fn a_song_path_opens_with_or_without_the_option() {
        let expected = Some("/music/My Song.overdaw.json".to_owned());
        for args in [
            &["My Song.overdaw.json"][..],
            &["--open-project", "My Song.overdaw.json"],
            &["--pattern-desk", "My Song.overdaw.json"],
            &["--pattern-desk", "--open-project", "My Song.overdaw.json"],
            &["My Song.overdaw.json", "--pattern-desk"],
            &["--", "My Song.overdaw.json"],
            &["/music/My Song.overdaw.json"],
        ] {
            assert_eq!(song(args), expected, "{args:?}");
        }
        assert_eq!(song(&["--", "-odd.json"]), Some("/music/-odd.json".into()));
        for args in [
            &[][..],
            &["--open-project"],
            &["--pattern-desk"],
            &["-psn_0_12345"],
            &[""],
        ] {
            assert_eq!(song(args), None, "{args:?}");
        }
    }

    #[test]
    fn a_song_named_at_launch_is_not_covered_by_the_start_screen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Song.overdaw.json");
        let mut project = daw_core::Project::demo_4bar();
        project.name = "Double-clicked".to_owned();
        project.save_to_file(&path).unwrap();

        let mut app = DawApp::new();
        app.layout.show_start = true;
        app.open_at_launch(dir.path().join("Gone.overdaw.json"), 0.0);
        assert!(app.layout.show_start, "nothing opened: offer the others");
        app.open_at_launch(path.clone(), 0.0);
        assert_eq!(app.doc.path.as_deref(), Some(path.as_path()));
        assert_eq!(app.project.name, "Double-clicked");
        assert!(!app.layout.show_start);
    }
}
