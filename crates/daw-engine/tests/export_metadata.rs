//! Exercise the same offline engine that renders the desktop Export dialog.
use daw_core::Project;
use daw_engine::{
    ExportConfig, ExportFormat, ExportMetadata, ExportOptions, ExportRange, WavFormat,
    decode_audio_file, export_project_to_audio,
};
use std::path::Path;

fn export(format: ExportFormat, path: &Path, metadata: Option<&ExportMetadata>) {
    let mut song = Project::demo_4bar();
    song.transport.loop_region.start_tick = 0;
    song.transport.loop_region.end_tick = 240;
    let summary = export_project_to_audio(
        &song,
        path,
        ExportConfig {
            sample_rate: 8_000,
            container: Some(format),
            range: ExportRange::LoopRegion,
            tail_secs: 0.0,
            // Also cover the two-pass normalized WAV writer.
            normalize_peak_ceiling_db: Some(-2.0),
            ..ExportConfig::default()
        },
        ExportOptions {
            metadata,
            ..ExportOptions::default()
        },
    )
    .expect("render demo through the offline export engine");
    assert!(summary.peak_amplitude > 0.01);
}

fn native_metadata(format: ExportFormat) {
    let dir = tempfile::tempdir().expect("create isolated export directory");
    let render = |name: &str, tags: Option<&ExportMetadata>| {
        let path = dir.path().join(name).with_extension(format.extension());
        export(format, &path, tags);
        path
    };
    let bare = render("bare", None);
    let blanks = render(
        "blank-tags",
        Some(&ExportMetadata {
            title: "  ".into(),
            artist: "\0".into(),
            album: "".into(),
        }),
    );
    assert_eq!(
        std::fs::read(&bare).expect("read untagged export"),
        std::fs::read(&blanks).expect("read export with blank tags"),
        "blank fields must not change the container"
    );
    let tagged = render(
        "tagged",
        Some(&ExportMetadata {
            title: "T\0é".into(),
            artist: "AB".into(),
            album: "LP".into(),
        }),
    );
    let bytes = std::fs::read(&tagged).expect("read tagged export");
    if matches!(format, ExportFormat::Wav(_)) {
        // RIFF LIST/INFO children have a NUL-terminated payload and even-byte padding;
        // three-byte payloads get one extra pad byte not counted in the child length.
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().expect("RIFF length has four bytes"))
                as usize,
            bytes.len() - 8
        );
        let list =
            b"LIST\x28\0\0\0INFOINAM\x04\0\0\0T\xc3\xa9\0IART\x03\0\0\0AB\0\0IPRD\x03\0\0\0LP\0\0";
        assert!(
            bytes.windows(list.len()).any(|window| window == list),
            "missing RIFF INFO tags"
        );
    } else {
        // Use a decoder independent of our writer to parse the Vorbis comment block.
        let stream = symphonia::core::io::MediaSourceStream::new(
            Box::new(std::fs::File::open(&tagged).expect("open tagged FLAC for probing")),
            Default::default(),
        );
        let mut probe = symphonia::default::get_probe()
            .format(
                &Default::default(),
                stream,
                &Default::default(),
                &Default::default(),
            )
            .expect("probe the tagged FLAC container");
        let mut meta = probe.format.metadata();
        let revision = meta.skip_to_latest().expect("missing FLAC metadata");
        let tag = |name: &str| {
            revision
                .tags()
                .iter()
                .find(|t| t.key.eq_ignore_ascii_case(name))
                .map(|t| t.value.to_string())
        };
        assert_eq!(tag("TITLE").as_deref(), Some("Té"));
        assert_eq!(tag("ARTIST").as_deref(), Some("AB"));
        assert_eq!(tag("ALBUM").as_deref(), Some("LP"));
    }
    let original = decode_audio_file(&bare).expect("decode untagged audio");
    let decoded = decode_audio_file(&tagged).expect("decode tagged audio");
    assert_eq!(original.left_slice(), decoded.left_slice());
    assert_eq!(original.right_slice(), decoded.right_slice());
}

#[test]
fn native_wavs_keep_export_tags_without_changing_samples() {
    for bits in [WavFormat::Pcm16, WavFormat::Pcm24, WavFormat::Float32] {
        native_metadata(ExportFormat::Wav(bits));
    }
}

#[test]
fn native_flacs_keep_export_tags_without_changing_samples() {
    for format in [ExportFormat::Flac16, ExportFormat::Flac24] {
        native_metadata(format);
    }
}
