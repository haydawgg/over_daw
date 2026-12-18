//! Downloads a YouTube (or other yt-dlp-supported) video's audio as an MP3
//! the DAW can import as an ordinary audio clip.
//!
//! `yt-dlp` fetches the best audio stream and, through `ffmpeg`, converts it
//! to a VBR V0 MP3 inside a temp dir. The finished file is then copied into
//! the destination folder under the video's title without ever overwriting
//! an existing file. Cancellation kills the child processes, and the temp
//! dir is removed on every exit path.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use crate::ingest::{
    PROBE_TIMEOUT, find_download_tools, run_checked, run_probe, validate_download_url,
};
use crate::{Result, check_cancelled, msg};

/// Longest video accepted. Imported clips are decoded fully into memory
/// (the engine caps a decode at 64 Mi frames, about 23 minutes at 48 kHz),
/// so stay comfortably below that.
pub const MAX_IMPORT_DURATION_SECS: f64 = 20.0 * 60.0;

/// Stem used when the video's title is unknown or has no usable characters.
const FALLBACK_STEM: &str = "YouTube Audio";
/// Longest file stem taken from a video title, in characters.
const MAX_STEM_CHARS: usize = 80;

/// What the download is doing, for the progress line in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reading the video's title and duration.
    Checking,
    /// Downloading the audio stream and converting it to MP3.
    Downloading,
    /// Copying the MP3 into the destination folder.
    Saving,
}

impl Stage {
    /// Short, user-facing description.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking video…",
            Self::Downloading => "Downloading audio and converting to MP3…",
            Self::Saving => "Saving MP3…",
        }
    }
}

/// Downloads `url`'s audio as an MP3 into `dest_dir` (created if missing)
/// and returns the new file's path. The file is named after the video's
/// title; an existing file of that name is never replaced (a ` (2)`, ` (3)`,
/// … suffix is added instead).
pub fn download_youtube_mp3(
    url: &str,
    dest_dir: &Path,
    cancel: &AtomicBool,
    stage: &dyn Fn(Stage),
) -> Result<PathBuf> {
    let url = validate_download_url(url)?;
    let (yt_dlp, ffmpeg) = find_download_tools()?;
    check_cancelled(cancel)?;

    stage(Stage::Checking);
    let metadata = probe_metadata(&yt_dlp, url, cancel)?;
    if let Some(duration) = metadata.duration_secs
        && duration > MAX_IMPORT_DURATION_SECS
    {
        return Err(msg(format!(
            "the video is {:.1} minutes long; Import YouTube Audio supports at most \
             {:.0} minutes",
            duration / 60.0,
            MAX_IMPORT_DURATION_SECS / 60.0
        )));
    }
    check_cancelled(cancel)?;

    stage(Stage::Downloading);
    let work = tempfile::Builder::new()
        .prefix("overdaw-youtube-")
        .tempdir()
        .map_err(|err| msg(format!("could not create temp dir: {err}")))?;
    let template = work.path().join("source.%(ext)s");
    let mut cmd = Command::new(&yt_dlp);
    cmd.args([
        "--no-playlist",
        "--ignore-config",
        "--no-warnings",
        "--retries",
        "10",
        "--fragment-retries",
        "10",
        "--extractor-retries",
        "5",
        "--socket-timeout",
        "15",
        "--max-filesize",
        "300M",
        "-f",
        "bestaudio/best",
        "--extract-audio",
        "--audio-format",
        "mp3",
        "--audio-quality",
        "0",
        "--ffmpeg-location",
    ])
    .arg(&ffmpeg)
    .arg("-o")
    .arg(&template)
    .arg("--")
    .arg(url);
    run_checked(
        &mut cmd,
        "yt-dlp",
        "install yt-dlp and make sure it is on PATH",
        &work.path().join("yt-dlp.log"),
        cancel,
    )?;
    check_cancelled(cancel)?;

    let mp3 = find_mp3(work.path())?;
    stage(Stage::Saving);
    std::fs::create_dir_all(dest_dir).map_err(|err| {
        msg(format!(
            "could not create the folder {}: {err}",
            dest_dir.display()
        ))
    })?;
    let stem = metadata
        .title
        .as_deref()
        .map_or_else(|| FALLBACK_STEM.to_owned(), safe_file_stem);
    copy_to_unique(&mp3, dest_dir, &stem)
}

#[derive(Debug, Default, PartialEq)]
struct Metadata {
    duration_secs: Option<f64>,
    title: Option<String>,
}

/// Best-effort title and duration lookup: an error or timeout yields empty
/// metadata (the download then proceeds with a fallback name, bounded by
/// `--max-filesize` and the decoder's own length cap). Only cancellation is
/// an error.
fn probe_metadata(yt_dlp: &Path, url: &str, cancel: &AtomicBool) -> Result<Metadata> {
    let mut cmd = Command::new(yt_dlp);
    cmd.args([
        "--skip-download",
        "--no-playlist",
        "--ignore-config",
        "--no-warnings",
        "--socket-timeout",
        "15",
        "--print",
        "%(duration)s",
        "--print",
        "%(title)s",
    ])
    .arg("--")
    .arg(url);
    Ok(run_probe(&mut cmd, cancel, PROBE_TIMEOUT)?
        .map(|stdout| parse_metadata(&stdout))
        .unwrap_or_default())
}

/// Parses the probe's two `--print` lines: the duration in seconds (or `NA`)
/// and the title (or `NA`).
fn parse_metadata(output: &str) -> Metadata {
    let mut lines = output.lines();
    let duration_secs = lines
        .next()
        .and_then(|line| line.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0);
    let title = lines
        .next()
        .map(str::trim)
        .filter(|title| !title.is_empty() && *title != "NA")
        .map(str::to_owned);
    Metadata {
        duration_secs,
        title,
    }
}

/// The MP3 yt-dlp left in `dir`.
fn find_mp3(dir: &Path) -> Result<PathBuf> {
    std::fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
        })
        .ok_or_else(|| msg("yt-dlp finished but produced no MP3 file"))
}

/// Turns a video title into a file stem that is valid on every platform:
/// path separators, reserved punctuation and control characters become
/// spaces, runs of spaces collapse, length is capped, and leading/trailing
/// dots and spaces (hidden files, Windows trimming) are removed.
fn safe_file_stem(title: &str) -> String {
    const ALLOWED: &[char] = &[
        ' ', '-', '_', '(', ')', '[', ']', '&', '\'', ',', '.', '!', '#', '+', '@', '~',
    ];
    let mut stem = String::new();
    for c in title.chars() {
        let c = if c.is_alphanumeric() || ALLOWED.contains(&c) {
            c
        } else {
            ' '
        };
        if c == ' ' && (stem.is_empty() || stem.ends_with(' ')) {
            continue;
        }
        stem.push(c);
        if stem.chars().count() >= MAX_STEM_CHARS {
            break;
        }
    }
    let stem = stem.trim_matches(|c| c == ' ' || c == '.');
    let reserved = {
        let upper = stem.to_ascii_uppercase();
        matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit())
    };
    if stem.is_empty() {
        FALLBACK_STEM.to_owned()
    } else if reserved {
        format!("{stem} audio")
    } else {
        stem.to_owned()
    }
}

/// Copies `source` into `dir` as `<stem>.mp3`, or `<stem> (n).mp3` when that
/// name is taken. Each name is claimed with `create_new`, so a file that
/// already exists is never overwritten. A failed copy removes its partial
/// output.
fn copy_to_unique(source: &Path, dir: &Path, stem: &str) -> Result<PathBuf> {
    for n in 1..=999 {
        let name = if n == 1 {
            format!("{stem}.mp3")
        } else {
            format!("{stem} ({n}).mp3")
        };
        let dest = dir.join(name);
        let mut output = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(msg(format!("could not create {}: {err}", dest.display())));
            }
        };
        let copied = std::fs::File::open(source)
            .and_then(|mut input| std::io::copy(&mut input, &mut output))
            .and_then(|_| output.sync_all());
        drop(output);
        return match copied {
            Ok(()) => Ok(dest),
            Err(err) => {
                let _ = std::fs::remove_file(&dest);
                Err(msg(format!("could not write {}: {err}", dest.display())))
            }
        };
    }
    Err(msg(format!(
        "too many files named \"{stem}\" in {}",
        dir.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_parses_duration_and_title() {
        assert_eq!(
            parse_metadata("187.0\nLo-fi Beat \"Rain\" (prod. X)\n"),
            Metadata {
                duration_secs: Some(187.0),
                title: Some("Lo-fi Beat \"Rain\" (prod. X)".to_owned()),
            }
        );
        assert_eq!(parse_metadata("NA\nNA\n"), Metadata::default());
        assert_eq!(parse_metadata(""), Metadata::default());
        assert_eq!(parse_metadata("-3\n  \n"), Metadata::default());
    }

    #[test]
    fn file_stems_are_safe_on_every_platform() {
        assert_eq!(
            safe_file_stem("Dark Trap Type Beat - \"Night\" | 140 BPM"),
            "Dark Trap Type Beat - Night 140 BPM"
        );
        assert_eq!(safe_file_stem("a/b\\c:d*e?f<g>h"), "a b c d e f g h");
        assert_eq!(safe_file_stem("..hidden.."), "hidden");
        assert_eq!(safe_file_stem("   "), FALLBACK_STEM);
        assert_eq!(safe_file_stem("???"), FALLBACK_STEM);
        assert_eq!(safe_file_stem("con"), "con audio");
        assert_eq!(safe_file_stem("COM1"), "COM1 audio");
        assert_eq!(safe_file_stem("Café – Ünïcode"), "Café Ünïcode");
        assert_eq!(
            safe_file_stem(&"x".repeat(500)).chars().count(),
            MAX_STEM_CHARS
        );
    }

    #[test]
    fn copies_never_overwrite_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mp3");
        std::fs::write(&source, b"new").unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("Beat.mp3"), b"old").unwrap();

        let first = copy_to_unique(&source, &dest, "Beat").unwrap();
        assert_eq!(first, dest.join("Beat (2).mp3"));
        let second = copy_to_unique(&source, &dest, "Beat").unwrap();
        assert_eq!(second, dest.join("Beat (3).mp3"));
        assert_eq!(std::fs::read(dest.join("Beat.mp3")).unwrap(), b"old");
        assert_eq!(std::fs::read(&first).unwrap(), b"new");
    }

    #[test]
    fn finds_the_converted_mp3() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("yt-dlp.log"), b"log").unwrap();
        assert!(find_mp3(dir.path()).is_err());
        std::fs::write(dir.path().join("source.MP3"), b"ID3").unwrap();
        assert_eq!(
            find_mp3(dir.path()).unwrap().file_name().unwrap(),
            "source.MP3"
        );
    }

    /// Network + yt-dlp + ffmpeg: `cargo test -p daw-transcribe -- --ignored
    /// downloads_a_real_video`. Downloads YouTube's first video (19 s).
    #[test]
    #[ignore = "needs network, yt-dlp and ffmpeg"]
    fn downloads_a_real_video_as_a_decodable_mp3() {
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = download_youtube_mp3(
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            dir.path(),
            &cancel,
            &|_| {},
        )
        .unwrap();
        assert_eq!(path.extension().unwrap(), "mp3");
        let decoded = daw_engine::decode_audio_file(&path).unwrap();
        let secs = decoded.duration_secs();
        assert!((15.0..25.0).contains(&secs), "{secs}");
    }

    #[test]
    fn rejects_bad_urls_before_running_tools() {
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let err = download_youtube_mp3("not a url", dir.path(), &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("YouTube URL"), "{err}");
        let err = download_youtube_mp3("ftp://example.com/x", dir.path(), &cancel, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a URL"), "{err}");
    }
}
