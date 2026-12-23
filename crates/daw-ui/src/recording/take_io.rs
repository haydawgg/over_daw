//! Take files on disk: finalizing, splicing journal parts, publishing and reading.

use super::*;

pub(super) fn finalize_take(
    stopped: StoppedTake,
    settings: &FinalizeSettings,
    publish: bool,
) -> Option<FinalizedTake> {
    finalize_take_with_manifest_writer(stopped, settings, publish, write_manifest)
}

fn finalize_take_with_manifest_writer(
    stopped: StoppedTake,
    settings: &FinalizeSettings,
    publish: bool,
    commit_manifest: impl FnOnce(&Path, &RecordingManifest) -> std::io::Result<()>,
) -> Option<FinalizedTake> {
    let StoppedTake {
        track_id,
        audio,
        pass_frames,
        destination,
    } = stopped;
    let (dropped, stream_errors) = settings.input_counters.map_or((0, 0), |(dropped, errors)| {
        (
            dropped.saturating_sub(audio.dropped_at_start),
            errors.saturating_sub(audio.errors_at_start),
        )
    });
    let total_frames_before = audio.captured_frames() as usize;
    let AudioTake {
        gaps,
        mut samples,
        sample_rate,
        journal,
        journal_error,
        ..
    } = audio;
    if total_frames_before == 0 {
        return None;
    }
    // `samples` is now only the not-yet-journaled tail; the journal file
    // holds the captured prefix. Finishing flushes the tail, then
    // publication splices from disk (bounded memory) instead of
    // re-encoding a whole-take RAM buffer.
    let recovery = journal.map(|journal| {
        if publish {
            // Bounded: a stalled storage device parks the take instead of
            // wedging finalization (and every guard waiting on it) forever.
            journal.finish_keep_timeout(&mut samples, std::time::Duration::from_secs(30))
        } else {
            journal.keep_queued()
        }
    });
    let complete = recovery.as_ref().filter(|journal| journal.complete);
    let mut warning = recovery
        .as_ref()
        .and_then(|journal| journal.error.clone())
        .or(journal_error)
        .or_else(|| {
            (recovery.is_some() && complete.is_none())
                .then(|| "Recording journal is incomplete".to_owned())
        });
    let mut offset_ms = f64::from(settings.offset_ms);
    if record_offset_frames(offset_ms, sample_rate) >= total_frames_before as i64 {
        offset_ms = 0.0;
        warning.get_or_insert_with(|| {
            "The record offset exceeded the take length. The original audio was kept.".to_owned()
        });
    }
    // Silence for the part of the first loop pass that was not recorded is
    // a negative offset: it goes through the same splice.
    let to_frames = |secs: f64| (secs * f64::from(sample_rate)).round() as usize;
    let lead = to_frames(settings.loop_lead.missing_secs);
    offset_ms -= settings.loop_lead.missing_secs * 1000.0;
    let offset_frames = record_offset_frames(offset_ms, sample_rate);
    let frames =
        (total_frames_before as i64 - offset_frames.max(0) + (-offset_frames).max(0)) as usize;
    // Punch-out counts from the recording start, the stored take from the lead.
    let max_frames = settings
        .max_frames
        .map(|frames| frames.saturating_add(lead));
    let limit = max_frames.unwrap_or(usize::MAX);
    let trim_end = frames > limit;
    let frames = frames.min(limit);
    let mut take_offsets = Vec::new();
    if settings.loop_span.is_some() {
        let rate = f64::from(sample_rate.max(1));
        take_offsets.push(to_frames(settings.loop_lead.pickup_secs) as f64 / rate);
        for frame in pass_frames {
            // The pass stamp counts song time from the recording start. The
            // record offset has already moved the stored audio onto song
            // time, so it does not shift the stamp as well.
            let frame = frame.saturating_add(lead);
            // Do not turn a punch exactly at the wrap into a short extra take.
            if frame >= limit {
                break;
            }
            let seconds = frame as f64 / rate;
            if frame < frames
                && take_offsets
                    .last()
                    .is_some_and(|previous| seconds > *previous)
            {
                take_offsets.push(seconds);
            }
        }
    }
    if recovery.is_none() {
        apply_record_offset(&mut samples, offset_ms, sample_rate);
        samples.truncate(frames.saturating_mul(2));
    }
    // A journal that stopped on an I/O error (disk full) still holds its
    // prefix, and the writer handed every later sample back to `samples`:
    // rebuild the whole take in memory instead of losing the tail.
    let rebuilt = recovery
        .as_ref()
        .filter(|journal| !journal.complete)
        .and_then(|journal| {
            let prefix = usize::try_from(journal.file_prefix_samples?).ok()?;
            let parts = if journal.parts.is_empty() {
                std::slice::from_ref(&journal.path)
            } else {
                journal.parts.as_slice()
            };
            if prefix.checked_add(samples.len())? != total_frames_before.checked_mul(2)? {
                return None;
            }
            let mut all = crate::recording_journal::read_journal_prefix(parts, prefix).ok()?;
            all.append(&mut samples);
            apply_record_offset(&mut all, offset_ms, sample_rate);
            all.truncate(frames.saturating_mul(2));
            Some(all)
        });
    if rebuilt.is_some() {
        warning = Some(match warning {
            Some(warning) => format!("{warning}. The whole take was kept in memory"),
            None => "The recording journal stopped. The whole take was kept in memory".to_owned(),
        });
    }
    let placement = |journal: &FinishedJournal, path: &Path| RecordingManifest {
        published_path: path.to_owned(),
        track_id,
        start_tick: settings.start_tick,
        sample_rate,
        loop_span: settings.loop_span,
        take_offsets: take_offsets.clone(),
        project_path: settings.project_path.clone(),
        parts: journal.parts.clone(),
    };
    let mut media = None;
    if let Some(destination) = destination.filter(|_| publish) {
        let published = match &recovery {
            // Journaled takes publish from disk (link, copy or splice), never
            // from a whole-take RAM buffer. An incomplete journal parks
            // as its durable prefix file below instead of publishing.
            Some(journal) if complete.is_some() => publish_journal_take(
                &destination,
                journal,
                &placement(journal, &journal.path),
                offset_frames,
                trim_end.then_some(limit),
            ),
            // The journal failed but the take was rebuilt in memory: publish
            // it the in-memory way (the project folder may be on another
            // drive than the journal).
            Some(_) if rebuilt.is_some() => publish_take(
                &destination,
                None,
                false,
                None,
                sample_rate,
                rebuilt.as_deref().unwrap_or_default(),
            ),
            Some(_) => Err("Recording journal is incomplete; the take was parked \
                 (see Recovered Takes after restarting)"
                .to_owned()),
            // No journal (tests / no data dir): the pending tail is the
            // whole take, published the original in-memory way.
            None => publish_take(&destination, None, false, None, sample_rate, &samples),
        };
        match published {
            Ok((published, cleanup_warning)) => {
                media = Some(published);
                warning = warning.or(cleanup_warning);
            }
            Err(err) => {
                warning = Some(match warning {
                    Some(warning) => format!("{err}. {warning}"),
                    None => err,
                })
            }
        }
    }
    // Transaction manifest: durable placement metadata for the published
    // WAV, written before completion reaches the UI and removed only
    // after the referencing project/snapshot is persisted (see
    // `land_finalized_recordings`). Skipped without a journal (tests).
    let mut parked_publication = None;
    if let (Some(published), Some(journal)) = (&media, &recovery)
        && let Err(err) = commit_manifest(&journal.path, &placement(journal, &published.path))
    {
        if journal.complete
            && is_unedited_single_part(journal, offset_frames, trim_end.then_some(limit))
        {
            // The write-ahead record still names the retained journal. Don't
            // let the project reference a *different* WAV before recovery can
            // identify that placement. Retry/Save Take As owns this publication.
            parked_publication = media.take().map(|published| published.path);
            warning = Some(format!(
                "Recording audio is safe but its recovery manifest could not be updated: {err}. The take was parked"
            ));
        } else {
            warning.get_or_insert_with(|| {
                format!("Recording saved, but its recovery manifest could not be written: {err}")
            });
        }
    }
    if stream_errors > 0 {
        warning.get_or_insert_with(|| {
            format!(
                "The audio input reported {} during the take. The recording may be incomplete.",
                crate::theme::counted(stream_errors as usize, "error")
            )
        });
    }
    let source = if let Some(path) = parked_publication {
        ParkedSamples::File {
            path,
            offset_ms: 0.0,
        }
    } else if media.is_some() {
        ParkedSamples::Memory(Vec::new())
    } else if let Some(rebuilt) = rebuilt {
        ParkedSamples::Memory(rebuilt)
    } else if let Some(journal) = &recovery {
        if !journal.complete {
            ParkedSamples::Pending {
                tail: samples,
                expected: total_frames_before.saturating_mul(2),
                offset_ms,
            }
        } else {
            ParkedSamples::File {
                path: journal
                    .parts
                    .first()
                    .cloned()
                    .unwrap_or_else(|| journal.path.clone()),
                offset_ms,
            }
        }
    } else {
        ParkedSamples::Memory(samples)
    };
    Some(FinalizedTake {
        take: UnsavedTake {
            max_frames,
            track_id,
            start_tick: settings.start_tick,
            source,
            recovery,
            sample_rate,
            dropped,
            stream_errors,
            gaps: gaps
                .into_iter()
                .filter_map(|(a, b)| {
                    let shifted = |v: u64| {
                        (v as i128 - i128::from(offset_frames)).clamp(0, frames as i128) as f64
                            / f64::from(sample_rate.max(1))
                    };
                    let (a, b) = (shifted(a), shifted(b));
                    (a < b).then_some((a, b))
                })
                .collect(),
            take_offsets,
            loop_span: settings.loop_span,
        },
        media,
        warning,
    })
}

fn is_unedited_single_part(
    journal: &FinishedJournal,
    offset_frames: i64,
    max_frames: Option<usize>,
) -> bool {
    offset_frames == 0 && max_frames.is_none() && journal.parts.len() == 1
}

/// Publishes a completed journal into the project media folder: adopts
/// the single-part journal without unlinking it when no offset applies, else
/// stream-splices the parts (skipping/prepending record-offset frames)
/// into a fresh WAV with bounded memory. The normal file decoder maps
/// long takes from a temp file rather than loading them back into RAM.
fn publish_journal_take(
    destination: &RecordingDestination,
    journal: &FinishedJournal,
    placement: &RecordingManifest,
    offset_frames: i64,
    max_frames: Option<usize>,
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path: PathBuf| -> Result<PublishedTake, String> {
        let decoded = daw_engine::decode_audio_file(&path).map_err(|err| err.to_string())?;
        Ok(PublishedTake {
            frames: decoded.frame_count(),
            decoded,
            path,
        })
    };
    if is_unedited_single_part(journal, offset_frames, max_frames) {
        // Journal and final WAV have the same contents on this path. Write
        // placement for the already sealed, leased journal first, so startup
        // can recover the take even if we stop before retargeting the manifest.
        let source = &journal.parts[0];
        let mut media = make_media(source.clone())?;
        write_manifest(&journal.path, placement).map_err(|err| {
            format!("Could not prepare recording recovery: {err}. The take was parked")
        })?;
        media.path = daw_core::file_io::link_or_copy_file_unique(
            source,
            &destination.dir,
            &destination.name,
        )
        .map_err(|err| format!("Could not publish recording: {err}"))?;
        return Ok((media, None));
    }
    // Rolled, offset or trimmed takes must be spliced instead.
    let skip = offset_frames.max(0) as usize;
    let prepend = (-offset_frames).max(0) as usize;
    let (path, _) = splice_journal_parts(
        &journal.parts,
        destination,
        placement.sample_rate,
        skip,
        prepend,
        max_frames.unwrap_or(usize::MAX),
    )?;
    Ok((make_media(path)?, None))
}

/// Stream-copies journal parts into one staged WAV (bounded buffers),
/// dropping `skip_frames` from the front and/or prepending silence.
fn splice_journal_parts(
    parts: &[PathBuf],
    destination: &RecordingDestination,
    sample_rate: u32,
    skip_frames: usize,
    prepend_frames: usize,
    max_frames: usize,
) -> Result<(PathBuf, usize), String> {
    std::fs::create_dir_all(&destination.dir)
        .map_err(|err| format!("Could not create {}: {err}", destination.dir.display()))?;
    for _attempt in 0..16 {
        let path = daw_core::file_io::unique_destination(&destination.dir, &destination.name);
        let mut staged = daw_core::file_io::AtomicFile::create(&path)
            .map_err(|err| format!("Could not save the recording to {}: {err}", path.display()))?;
        let written = {
            let out_file = staged
                .file_mut()
                .try_clone()
                .map_err(|err| err.to_string())?;
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: sample_rate.max(1),
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::new(std::io::BufWriter::new(out_file), spec)
                .map_err(|err| err.to_string())?;
            let mut frames = 0_usize;
            let mut silence_left = prepend_frames.min(max_frames);
            while silence_left > 0 {
                let n = silence_left.min(8192);
                for _ in 0..n * 2 {
                    writer
                        .write_sample(0.0_f32)
                        .map_err(|err| err.to_string())?;
                }
                frames += n;
                silence_left -= n;
            }
            let mut to_skip = skip_frames;
            for part in parts {
                if frames >= max_frames {
                    break;
                }
                let mut reader = hound::WavReader::open(part).map_err(|err| err.to_string())?;
                let part_spec = reader.spec();
                if part_spec.channels != 2
                    || part_spec.sample_format != hound::SampleFormat::Float
                    || part_spec.bits_per_sample != 32
                {
                    return Err(format!(
                        "journal part {} has an unexpected WAV layout",
                        part.display()
                    ));
                }
                let mut samples = reader.samples::<f32>();
                while frames < max_frames {
                    let want = if to_skip > 0 {
                        (to_skip * 2).min(16384)
                    } else {
                        (max_frames - frames).min(8192) * 2
                    };
                    let chunk: Vec<f32> = samples
                        .by_ref()
                        .take(want)
                        .collect::<Result<Vec<f32>, _>>()
                        .map_err(|err| err.to_string())?;
                    if chunk.is_empty() {
                        break;
                    }
                    if to_skip > 0 {
                        to_skip = to_skip.saturating_sub(chunk.len() / 2);
                    } else {
                        for sample in &chunk {
                            writer
                                .write_sample(*sample)
                                .map_err(|err| err.to_string())?;
                        }
                        frames += chunk.len() / 2;
                    }
                    if chunk.len() < want {
                        break;
                    }
                }
            }
            writer.finalize().map_err(|err| err.to_string())?;
            frames
        };
        match staged.commit(false) {
            Ok(()) => return Ok((path, written)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

pub(super) fn publish_take(
    destination: &RecordingDestination,
    forced_path: Option<&Path>,
    forced_overwrite: bool,
    journal: Option<&Path>,
    sample_rate: u32,
    samples: &[f32],
) -> Result<(PublishedTake, Option<String>), String> {
    let make_media = |path| PublishedTake {
        path,
        decoded: daw_engine::recording_to_decoded(sample_rate, samples),
        frames: samples.len() / 2,
    };
    if let Some(journal) = journal
        && forced_path.is_none()
        && let Ok(published) =
            daw_core::file_io::move_file_unique(journal, &destination.dir, &destination.name)
    {
        let warning = published.source_cleanup_error.map(|err| {
            format!(
                "Recording saved. Its recovery copy at {} could not be removed: {err}",
                journal.display()
            )
        });
        // Adopted by move: decode the published file (memory-mapped for
        // long takes) instead of copying the in-RAM samples again. The
        // samples were already read from this WAV by the caller, so on
        // the unexpected decode failure they remain a sound fallback.
        let decoded = daw_engine::decode_audio_file(&published.path)
            .unwrap_or_else(|_| daw_engine::recording_to_decoded(sample_rate, samples));
        let frames = decoded.frame_count();
        return Ok((
            PublishedTake {
                path: published.path,
                decoded,
                frames,
            },
            warning,
        ));
    }
    for _ in 0..16 {
        let path = forced_path.map_or_else(
            || daw_core::file_io::unique_destination(&destination.dir, &destination.name),
            Path::to_owned,
        );
        match daw_engine::write_recording_wav_with_overwrite(
            &path,
            sample_rate,
            samples,
            forced_overwrite,
        ) {
            Ok(()) => return Ok((make_media(path), None)),
            Err(hound::Error::IoError(ref err))
                if forced_path.is_none() && err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "Could not save the recording to {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not reserve a recording filename in {}",
        destination.dir.display()
    ))
}

/// Reads a take parked as a 32-bit float stereo WAV back into interleaved
/// samples. Parked journals are written by [`TakeJournal`] with exactly that
/// layout; anything else is reported instead of guessed at. Multi-part
/// journals are concatenated in part order.
pub(super) fn read_parked_take(path: &std::path::Path) -> Result<Vec<f32>, String> {
    let mut all = Vec::new();
    for part in journal_parts_for(path) {
        let mut reader = hound::WavReader::open(&part).map_err(|err| err.to_string())?;
        let spec = reader.spec();
        if spec.channels != 2
            || spec.sample_format != hound::SampleFormat::Float
            || spec.bits_per_sample != 32
        {
            return Err(format!(
                "expected stereo 32-bit float WAV, found {} channel(s), {} bits {:?}",
                spec.channels, spec.bits_per_sample, spec.sample_format
            ));
        }
        all.extend(
            reader
                .samples::<f32>()
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|err| err.to_string())?,
        );
    }
    Ok(all)
}

fn record_offset_frames(offset_ms: f64, sample_rate: u32) -> i64 {
    (offset_ms * f64::from(sample_rate) / 1000.0).round() as i64
}

/// Cancels interface latency in an interleaved stereo take: a positive offset drops the
/// late start, a negative one pads silence in front.
pub(super) fn apply_record_offset(samples: &mut Vec<f32>, offset_ms: f64, sample_rate: u32) {
    let offset = record_offset_frames(offset_ms, sample_rate);
    if offset > 0 {
        samples.drain(..(offset as usize * 2).min(samples.len()));
    } else if offset < 0 {
        samples.splice(
            0..0,
            std::iter::repeat_n(0.0, offset.unsigned_abs() as usize * 2),
        );
    }
}

#[cfg(test)]
#[path = "tests/publication_recovery.rs"]
mod publication_recovery;

#[cfg(test)]
mod tests {
    use super::*;

    fn parked_take(app: &DawApp, dir: &Path) -> UnsavedTake {
        let audio = AudioTake {
            journal: Some(TakeJournal::start(dir, "Vocal", 48_000).unwrap()),
            sample_rate: 48_000,
            samples: vec![0.25; 9_600],
            ..Default::default()
        };
        finalize_take(
            StoppedTake {
                track_id: app.project.tracks[0].id,
                audio,
                pass_frames: Vec::new(),
                destination: None,
            },
            &FinalizeSettings {
                start_tick: 0,
                offset_ms: 0.0,
                loop_span: None,
                loop_lead: LoopLead::default(),
                input_counters: None,
                project_path: app.doc.path.clone(),
                max_frames: None,
            },
            true,
        )
        .unwrap()
        .take
    }

    #[test]
    fn decode_failure_keeps_the_original_journal_available_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("Song.json"));
        let take = parked_take(&app, dir.path());
        let journal = take.recovery.as_ref().unwrap();
        assert!(journal.complete);
        assert_eq!(journal.parts.len(), 1);
        let destination = RecordingDestination {
            dir: dir.path().join("Recordings"),
            name: "Take.wav".into(),
        };
        // Make the real decoder reject this file, then restore the bytes
        // to simulate a temporary decoding failure without filling a disk.
        let original = std::fs::read(&journal.path).unwrap();
        std::fs::write(&journal.path, b"unreadable WAV").unwrap();
        assert!(
            publish_journal_take(
                &destination,
                journal,
                &publication_recovery::test_placement(journal),
                0,
                None
            )
            .is_err()
        );
        assert!(journal.path.is_file(), "the parked WAV must not have moved");
        assert!(!destination.dir.join(&destination.name).exists());
        std::fs::write(&journal.path, original).unwrap();
        app.recording.unsaved_takes.push(take);
        assert!(app.retry_unsaved_take(0.0));
        let clip = &app.project.tracks[0].audio_clips[0];
        assert_eq!(
            read_parked_take(Path::new(&clip.file_path)).unwrap(),
            vec![0.25; 9_600]
        );
    }

    #[test]
    fn save_take_as_cannot_overwrite_a_parked_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DawApp::new();
        app.doc.path = Some(dir.path().join("Song.json"));
        for _ in 0..2 {
            let take = parked_take(&app, dir.path());
            app.recording.unsaved_takes.push(take);
        }
        for index in [0, 1] {
            let path = app.recording.unsaved_takes[index]
                .recovery
                .as_ref()
                .unwrap()
                .path
                .clone();
            let original = std::fs::read(&path).unwrap();
            assert!(!app.commit_unsaved_take_to(&path, true, 0.0));
            assert_eq!(std::fs::read(path).unwrap(), original);
            assert_eq!(app.recording.unsaved_takes.len(), 2);
        }
        let safe = dir.path().join("Vocal saved.wav");
        assert!(app.commit_unsaved_take_to(&safe, false, 0.0));
        assert_eq!(read_parked_take(&safe).unwrap(), vec![0.25; 9_600]);
        assert_eq!(app.recording.unsaved_takes.len(), 1);
    }
}
