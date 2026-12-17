//! Prepare a sibling filename for a new master bounce. Naming is not
//! publication: the usual Export action must still verify the destination.

use super::{ExportDialog, ExportState, Path, PathBuf, TryRecvError, egui, mpsc};
use daw_engine::ExportError;
use std::io;

fn next_mix_path(path: &Path) -> io::Result<PathBuf> {
    let no_name = || io::Error::other("Cannot suggest another version. Choose another file.");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(no_name)?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .ok_or_else(no_name)?;
    // Only advance an explicit suffix (" v3", " V009"), never a title,
    // a dotted take number, or a tempo like "Song 120".
    let (prefix, mut number, width) = match stem.rsplit_once(' ') {
        Some((title, suffix))
            if !title.is_empty()
                && suffix.starts_with(['v', 'V'])
                && suffix.len() > 1
                && suffix[1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            let digits = &suffix[1..];
            let version = digits.parse::<u64>().map_err(|_| no_name())?;
            (
                stem[..stem.len() - digits.len()].to_owned(),
                version,
                digits.len(),
            )
        }
        _ => (format!("{stem} v"), 1, 1),
    };

    // Bound work on a crowded or slow volume; never reserve an empty file.
    for _ in 0..256 {
        number = number.checked_add(1).ok_or_else(no_name)?;
        let candidate = path.with_file_name(format!("{prefix}{number:0width$}.{ext}"));
        match candidate.symlink_metadata() {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(err) => return Err(err),
        }
    }
    Err(no_name())
}

impl ExportDialog {
    pub(super) fn find_mix_version(&mut self, ctx: egui::Context) {
        let Some(path) = self.destination.clone() else {
            return;
        };
        self.overwrite_mix = false;
        let (tx, rx) = mpsc::channel();
        self.state = match std::thread::Builder::new()
            .name("overdaw-mix-version".into())
            .spawn(move || {
                let _ = tx.send(next_mix_path(&path));
                ctx.request_repaint();
            }) {
            Ok(_) => ExportState::FindingVersion(rx),
            Err(err) => ExportState::Finished(Err(ExportError::Io(err))),
        };
    }

    /// The receiver belongs to this dialog state. Switching presets, changing
    /// projects, or closing the dialog drops it, ignoring any late reply.
    pub(super) fn poll_mix_version(&mut self) {
        let ExportState::FindingVersion(rx) = &self.state else {
            return;
        };
        if !self.open {
            self.state = ExportState::Idle;
            return;
        }
        self.state = match rx.try_recv() {
            Ok(Ok(path)) => {
                self.destination = Some(path);
                self.existing_mix = false;
                ExportState::Idle
            }
            Ok(Err(err)) => ExportState::Finished(Err(ExportError::Io(err))),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => ExportState::Finished(Err(ExportError::Io(
                io::Error::other("Could not find a free filename. Choose another file."),
            ))),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_files::ExportPreset;

    #[test]
    fn mix_version_skips_occupied_names_and_preserves_title_extension_and_padding() {
        let dir = tempfile::tempdir().unwrap();
        let next = |file: &str| next_mix_path(&dir.path().join(file)).unwrap();
        std::fs::write(dir.path().join("Demo v2.wav"), b"old").unwrap();
        std::fs::create_dir(dir.path().join("Demo v3.wav")).unwrap();
        assert_eq!(next("Demo.wav"), dir.path().join("Demo v4.wav"));
        assert_eq!(next("Mix.2 V009.FLAC"), dir.path().join("Mix.2 V010.FLAC"));
        assert_eq!(next("Café 128.mp3"), dir.path().join("Café 128 v2.mp3"));
        assert_eq!(next("Love v2b.ogg"), dir.path().join("Love v2b v2.ogg"));
        assert!(next_mix_path(&dir.path().join("Mix v18446744073709551615.wav")).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn mix_version_reply_cannot_replace_a_new_preset_or_closed_destination() {
        for close in [true, false] {
            let (tx, rx) = mpsc::channel();
            let mut export = ExportDialog {
                open: true,
                state: ExportState::FindingVersion(rx),
                destination: Some("mix.wav".into()),
                ..Default::default()
            };
            tx.send(Ok("mix v2.wav".into())).unwrap();
            if close {
                export.open = false;
            } else {
                export.choose_preset(ExportPreset::Stems);
            }
            export.poll_mix_version();
            assert!(matches!(export.state, ExportState::Idle));
            assert_eq!(export.destination, close.then(|| "mix.wav".into()));
        }
    }
}
