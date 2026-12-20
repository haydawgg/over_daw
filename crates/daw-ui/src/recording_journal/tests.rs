use super::*;

fn read(path: &Path) -> Vec<f32> {
    hound::WavReader::open(path)
        .unwrap()
        .into_samples::<f32>()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn finished_journal_excludes_recovery_until_its_owner_releases_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = TakeJournal::start(dir.path(), "Parked", 8_000).unwrap();
    let path = journal.path().to_path_buf();
    let take: Vec<f32> = (0..3 * CHUNK_SAMPLES + 18)
        .map(|i| i as f32 * 0.001)
        .collect();
    // Only part of the take is queued; finish_keep must hand over the
    // rest and wait for the final header before handing back ownership.
    assert!(journal.sync(&take[..CHUNK_SAMPLES]).is_none());
    let finished = journal.finish_keep(&take);
    assert!(finished.error.is_none(), "{:?}", finished.error);
    assert!(finished.complete, "every sample reached the file");
    assert_eq!(read(&finished.path), take);
    let recovered = dir.path().join("recovered");
    std::thread::scope(|scope| {
        assert!(
            scope
                .spawn(|| recover_orphans(dir.path(), &recovered))
                .join()
                .unwrap()
                .is_empty()
        );
    });
    assert!(path.exists());
    drop(finished);
    let files = recover_orphans(dir.path(), &recovered);
    assert_eq!(files.len(), 1);
    assert_eq!(read(&files[0]), take);
    assert!(!path.with_extension("lock").exists());
}

/// A mid-take write failure (disk full) must not lose anything: the file
/// keeps its readable prefix and every later sample, including those
/// handed to the writer after the failure, comes back to the owner.
#[test]
fn write_failure_mid_take_keeps_every_captured_sample() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let mut journal = TakeJournal::start(dir.path(), "Full disk", 8_000).unwrap();
    // Fail partway through the third chunk.
    journal
        .shared
        .fail_at
        .store((2 * CHUNK_SAMPLES + 100) as u64, Ordering::Relaxed);
    let take: Vec<f32> = (0..9 * CHUNK_SAMPLES + 6)
        .map(|i| (i % 1000) as f32 * 0.001)
        .collect();
    let mut pending = Vec::new();
    // Feed it live, a chunk at a time, polling like the UI does.
    for chunk in take.chunks(CHUNK_SAMPLES / 2) {
        pending.extend_from_slice(chunk);
        journal.append_pending(&mut pending);
        std::thread::sleep(Duration::from_millis(1));
    }
    let finished = journal.finish_keep_timeout(&mut pending, Duration::from_secs(10));
    assert!(!finished.complete);
    assert!(finished.error.is_some());
    let prefix = finished
        .file_prefix_samples
        .expect("a failed writer hands its tail back") as usize;
    assert_eq!(
        prefix,
        2 * CHUNK_SAMPLES,
        "only whole patched appends count"
    );
    let mut rebuilt = read_journal_prefix(&finished.parts, prefix).unwrap();
    rebuilt.extend_from_slice(&pending);
    assert_eq!(rebuilt, take, "prefix + reclaimed tail is the whole take");
}

#[test]
fn finish_keep_keeps_a_partial_journal_when_the_writer_died() {
    let dir = tempfile::tempdir().unwrap();
    let (journal, rx) = stalled_journal(dir.path());
    drop(rx);
    let finished = journal.finish_keep(&[0.5; 64]);
    assert!(!finished.complete);
    assert!(
        finished
            .error
            .as_deref()
            .is_some_and(|e| e.contains("journal")),
        "{:?}",
        finished.error
    );
}

#[test]
fn finish_keep_timeout_detaches_instead_of_blocking_on_a_stalled_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (mut journal, _rx) = stalled_journal(dir.path());
    // Fill the queue so the next send blocks, then finish with a
    // short deadline: must give up, detach, and report incomplete.
    let take: Vec<f32> = (0..(QUEUE_DEPTH + 2) * CHUNK_SAMPLES)
        .map(|i| i as f32)
        .collect();
    assert!(journal.sync(&take).is_none());
    let mut pending = std::mem::take(&mut journal.test_pending);
    let mut finished = journal.finish_keep_timeout(&mut pending, Duration::from_millis(50));
    // Neither a missing prefix nor backlog alone can be offered as complete.
    assert!(finished.restore_parked(&pending, take.len()).is_none());
    assert!(!finished.complete);
    assert!(
        finished
            .error
            .as_deref()
            .is_some_and(|e| e.contains("timed out")),
        "{:?}",
        finished.error
    );
}

#[test]
fn journal_mirrors_the_growing_take_and_deletes_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = TakeJournal::start(dir.path(), "Vox: lead", 48_000).unwrap();
    let path = journal.path().to_path_buf();
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Vox_ lead ")
    );
    let mut take = vec![0.1_f32, -0.1];
    journal.sync(&take);
    take.extend_from_slice(&[0.2, -0.2, 0.3, -0.3]);
    journal.sync(&take);
    journal.sync(&take); // nothing new
    let kept = journal.close_keep();
    assert_eq!(read(&kept), take);

    let journal = TakeJournal::start(dir.path(), "Gtr", 48_000).unwrap();
    let path = journal.path().to_path_buf();
    assert!(path.exists());
    drop(journal);
    // Deletion happens on the writer thread (drop never blocks).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!path.exists(), "a finished take's journal is deleted");
}

#[test]
fn header_is_valid_mid_recording_so_a_crash_keeps_audio() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
    let path = journal.path().to_path_buf();
    // The header is patched on every append, so even a crash inside
    // the first append window leaves a playable file.
    let first: Vec<f32> = (0..1_000).map(|i| (i as f32 / 1_000.0) - 0.5).collect();
    journal.sync(&first);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let frames = hound::WavReader::open(&path)
            .map(|reader| u64::from(reader.duration()))
            .unwrap_or(0);
        if frames as usize * 2 >= first.len() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "header never became valid"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::mem::forget(journal);
}

#[test]
fn repair_restores_zeroed_data_size_from_file_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 8_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..4800 {
        writer.write_sample(i as f32 * 0.001).unwrap();
    }
    writer.finalize().unwrap();
    // Simulate a crash before the first flush rewrote the sizes.
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 44);
    let data_at = bytes
        .windows(8)
        .position(|window| &window[..4] == b"data")
        .expect("data chunk");
    bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&36_u32.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        hound::WavReader::open(&path).unwrap().duration(),
        0,
        "torn header reads as empty before repair"
    );
    assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 2400);
    assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 2400);
}

#[test]
fn manifest_reconciles_a_published_take_into_recovered_takes() {
    // Crash window: the WAV was published into the project Recordings
    // folder but placement never reached a persisted project. The
    // manifest (still in the journal dir) must rescue the published
    // file, with its placement metadata, into Recovered Takes.
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    let recordings = dir.path().join("Recordings");
    std::fs::create_dir_all(&journal_dir).unwrap();
    std::fs::create_dir_all(&recordings).unwrap();
    let published = recordings.join("Vox 123.wav");
    {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&published, spec).unwrap();
        for sample in [0.5_f32, 0.5, 0.25, 0.25] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
    }
    let journal_path = journal_dir.join("Vox 999-1-0.wav");
    let manifest = RecordingManifest {
        published_path: published.clone(),
        track_id: 42,
        start_tick: 1920,
        sample_rate: 8_000,
        loop_span: Some((0, 3840)),
        take_offsets: vec![0.0],
        project_path: None,
        parts: Vec::new(),
    };
    write_manifest(&journal_path, &manifest).unwrap();

    let moved = recover_orphans(&journal_dir, &recovered);
    assert_eq!(moved.len(), 1);
    assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
    assert_eq!(
        read(&published),
        read(&moved[0]),
        "a saved project may reference the original"
    );
    assert!(
        recover_orphans(&journal_dir, &recovered).is_empty(),
        "recover only once"
    );
    assert!(
        !manifest_path_for(&journal_path).exists(),
        "consumed manifest removed from the journal dir"
    );
    let sidecar = moved[0].with_extension("manifest.json");
    let recovered_manifest = read_manifest(&sidecar).expect("placement sidecar survives");
    assert_eq!(recovered_manifest.track_id, 42);
    assert_eq!(recovered_manifest.start_tick, 1920);
}

const PLACED_TAKE_SAMPLES: [f32; 4] = [0.25, -0.25, 0.5, -0.5];

fn prepared_take_fixture(dir: &Path) -> (PathBuf, RecordingManifest) {
    let journal_dir = dir.join("journal");
    let mut journal = TakeJournal::start(&journal_dir, "Vox", 8_000).unwrap();
    journal.sync(&PLACED_TAKE_SAMPLES);
    let source = journal.close_keep();
    let record = RecordingManifest {
        published_path: source.clone(),
        track_id: 42,
        start_tick: 1_920,
        sample_rate: 8_000,
        loop_span: Some((1_920, 9_600)),
        take_offsets: vec![0.0],
        project_path: Some(dir.join("Song.overdaw.json")),
        parts: vec![source.clone()],
    };
    write_manifest(&source, &record).unwrap();
    (source, record)
}

#[test]
fn inaccessible_placement_defers_raw_recovery_including_rolled_parts() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    let (source, mut record) = prepared_take_fixture(dir.path());
    let second = journal_part_path(&source, 2);
    std::fs::copy(&source, &second).unwrap();
    record.parts.push(second.clone());
    // Simulate a temporarily undecodable sidecar without relying on OS permissions.
    let sidecar = manifest_path_for(&source);
    std::fs::write(&sidecar, b"{").unwrap();
    assert!(recover_orphans(&journal, &recovered).is_empty());
    assert!(source.exists() && second.exists());

    write_manifest(&source, &record).unwrap();
    let found = recover_orphans(&journal, &recovered);
    assert_eq!(found.len(), 1);
    let placement = read_manifest(&manifest_path_for(&found[0])).unwrap();
    assert_eq!(placement.start_tick, record.start_tick);
    assert_eq!(placement.track_id, record.track_id);
}

#[test]
fn prepared_recovery_does_not_use_a_name_with_an_existing_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    let (source, record) = prepared_take_fixture(dir.path());

    // Occupy only the sidecar, not the WAV. This is a deterministic
    // manifest publication error for an implementation that chooses the
    // output name by inspecting the audio file alone.
    std::fs::create_dir_all(&recovered).unwrap();
    let collision = recovered.join(source.file_name().unwrap());
    let occupied = manifest_path_for(&collision);
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"unrelated").unwrap();

    let found = recover_orphans_with_persisted(&journal_dir, &recovered, &[]);
    let [take] = found.as_slice() else {
        panic!("expected one recovered recording, got {found:?}");
    };
    let placement = read_manifest(&manifest_path_for(take)).expect("metadata must survive");
    assert_ne!(take, &collision);
    assert!(
        !collision.exists(),
        "do not leave a WAV without its metadata"
    );
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"unrelated");
    assert_eq!(placement.published_path, *take);
    assert_eq!(placement.project_path, record.project_path);
    assert_eq!(placement.loop_span, record.loop_span);
    assert_eq!(placement.take_offsets, record.take_offsets);
    assert_eq!(placement.track_id, 42);
    assert_eq!(placement.start_tick, 1_920);
    assert_eq!(read(take), PLACED_TAKE_SAMPLES);
    assert!(!source.exists());
    assert!(!manifest_path_for(&source).exists());
    assert!(
        recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty(),
        "restart must not duplicate the take"
    );
}

#[test]
fn failed_placement_stage_keeps_the_take_and_all_parts_for_retry() {
    for prepared in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let (source, mut record) = prepared_take_fixture(dir.path());
        if !prepared {
            // Model the other publication path: the finalized WAV is
            // outside the journal, with more than one valid WAV part.
            record.published_path = dir.path().join("Published.wav");
            std::fs::copy(&source, &record.published_path).unwrap();
            let part2 = journal_part_path(&source, 2);
            std::fs::copy(&source, &part2).unwrap();
            record.parts.push(part2);
            write_manifest(&source, &record).unwrap();
        }
        let original_bytes = std::fs::read(manifest_path_for(&source)).unwrap();
        let output_name = record.published_path.file_name().unwrap();
        let stage_calls = std::cell::Cell::new(0);
        let found = recover_orphans_inner(&journal_dir, &recovered, &[], |path, _| {
            stage_calls.set(stage_calls.get() + 1);
            assert_eq!(path, manifest_path_for(&recovered.join(output_name)));
            assert!(!recovered.join(output_name).exists());
            Err(io::Error::other("injected placement write failure"))
        });
        assert_eq!(stage_calls.get(), 1);
        assert!(found.is_empty(), "don't return an unplaced WAV");
        assert!(std::fs::read_dir(&recovered).unwrap().next().is_none());
        assert_eq!(
            std::fs::read(manifest_path_for(&source)).unwrap(),
            original_bytes,
            "original placement stays byte-for-byte intact"
        );
        for part in &record.parts {
            assert_eq!(read(part), PLACED_TAKE_SAMPLES);
        }
        assert_eq!(read(&record.published_path), PLACED_TAKE_SAMPLES);

        let retried = recover_orphans_with_persisted(&journal_dir, &recovered, &[]);
        assert_eq!(retried, [recovered.join(output_name)]);
        let take = &retried[0];
        let placement = read_manifest(&manifest_path_for(take)).unwrap();
        assert_eq!(placement.track_id, record.track_id);
        assert_eq!(placement.start_tick, record.start_tick);
        assert_eq!(placement.sample_rate, record.sample_rate);
        assert_eq!(placement.project_path, record.project_path);
        assert_eq!(placement.loop_span, record.loop_span);
        assert_eq!(placement.take_offsets, record.take_offsets);
        if prepared {
            assert_eq!(placement.published_path, *take);
        } else {
            assert_eq!(
                std::fs::read(manifest_path_for(take)).unwrap(),
                original_bytes
            );
            assert_eq!(read(&record.published_path), PLACED_TAKE_SAMPLES);
        }
        assert_eq!(read(take), PLACED_TAKE_SAMPLES);
        assert!(!manifest_path_for(&source).exists());
        assert!(record.parts.iter().all(|part| !part.exists()));
        assert!(recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty());
    }
}

#[test]
fn recovery_does_not_overwrite_a_wav_or_sidecar_that_wins_the_publication_race() {
    for wave_collision in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let journal_dir = dir.path().join("journal");
        let recovered = dir.path().join("recovered");
        let (source, _) = prepared_take_fixture(dir.path());
        let original_name = recovered.join(source.file_name().unwrap());
        let sidecar = manifest_path_for(&original_name);
        let collided_with = if wave_collision {
            &original_name
        } else {
            &sidecar
        };
        let moved = recover_orphans_inner(&journal_dir, &recovered, &[], |path, bytes| {
            let staged = stage_recovered_manifest(path, bytes)?;
            if path == sidecar {
                // The basename was free when we picked it, but another
                // writer claims one of the final names before commit.
                std::fs::write(collided_with, b"earlier file")?;
            }
            Ok(staged)
        });
        assert_eq!(std::fs::read(collided_with).unwrap(), b"earlier file");
        assert_eq!(moved.len(), 1);
        let target = &moved[0];
        assert_ne!(target, &original_name);
        if wave_collision {
            assert!(!sidecar.exists(), "no unmatched placement file");
        } else {
            assert!(!original_name.exists(), "the unmatched WAV was rolled back");
        }
        let record = read_manifest(&manifest_path_for(target)).unwrap();
        assert_eq!(record.published_path, *target);
        assert_eq!(record.track_id, 42);
        assert_eq!(record.start_tick, 1_920);
        assert_eq!(read(target), PLACED_TAKE_SAMPLES);
        assert!(!source.exists());
        assert!(!manifest_path_for(&source).exists());
        assert!(recover_orphans_with_persisted(&journal_dir, &recovered, &[]).is_empty());
    }
}

#[test]
fn manifest_path_derivation_round_trips() {
    // `take.manifest.json` must map back to `take.wav`, not
    // `take.manifest.wav` (what a plain `with_extension("wav")` yields).
    assert_eq!(
        journal_path_for_manifest(Path::new("take.manifest.json")),
        PathBuf::from("take.wav")
    );
    assert_eq!(
        journal_path_for_manifest(Path::new("/tmp/journal/take.manifest.json")),
        PathBuf::from("/tmp/journal/take.wav")
    );
    let journal = Path::new("Vox 1-2-3.part2.wav");
    let manifest = manifest_path_for(journal);
    assert_eq!(manifest, PathBuf::from("Vox 1-2-3.part2.manifest.json"));
    assert_eq!(journal_path_for_manifest(&manifest), journal);
}

#[test]
fn rolled_part_lease_excludes_other_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("take.part2.wav");
    let lease = acquire_part_lease(&part).expect("first lease is taken");
    assert!(
        acquire_part_lease(&part).is_none(),
        "a held rolled-part lease blocks a second session"
    );
    std::fs::write(&part, b"audio").unwrap();
    drop(lease);
    assert!(
        acquire_part_lease(&part).is_some(),
        "dropping the lease frees the part (the file exists, so its lock sidecar stays)"
    );
}

/// A published take plus journal parts and a manifest, ready for
/// `recover_orphans` variants. Returns the paths that matter.
fn published_take_fixture(dir: &Path) -> (PathBuf, PathBuf, Vec<PathBuf>) {
    let journal_dir = dir.join("journal");
    let recordings = dir.join("Recordings");
    std::fs::create_dir_all(&journal_dir).unwrap();
    std::fs::create_dir_all(&recordings).unwrap();
    let published = recordings.join("Vox 123.wav");
    std::fs::write(&published, b"published").unwrap();
    let part1 = journal_dir.join("Vox 999-1-0.wav");
    let part2 = journal_dir.join("Vox 999-1-0.part2.wav");
    std::fs::write(&part1, b"part one").unwrap();
    std::fs::write(&part2, b"part two").unwrap();
    let manifest = RecordingManifest {
        published_path: published.clone(),
        track_id: 42,
        start_tick: 1920,
        sample_rate: 8_000,
        loop_span: None,
        take_offsets: vec![0.0],
        project_path: None,
        parts: vec![part1.clone(), part2.clone()],
    };
    write_manifest(&part1, &manifest).unwrap();
    (journal_dir, published, vec![part1, part2])
}

#[test]
fn recovery_leaves_a_published_take_already_in_the_snapshot() {
    // The latest recovery snapshot already references the published
    // WAV: startup recovery must not move it to Recovered Takes from
    // underneath the project that snapshot is about to restore. The
    // redundant manifest/journal copies are released instead.
    let dir = tempfile::tempdir().unwrap();
    let (journal_dir, published, parts) = published_take_fixture(dir.path());
    let recovered = dir.path().join("recovered");

    let moved =
        recover_orphans_with_persisted(&journal_dir, &recovered, std::slice::from_ref(&published));
    assert!(moved.is_empty(), "nothing is recovered: {moved:?}");
    assert!(published.exists(), "published file stays in place");
    assert!(
        !manifest_path_for(&parts[0]).exists(),
        "consumed manifest removed"
    );
    for part in &parts {
        assert!(!part.exists(), "journal copy {} released", part.display());
    }
}

#[test]
fn recovery_skips_a_manifest_whose_rolled_part_is_live() {
    // While any journal part's lease is held by a live session, the
    // published take must not be moved out from under it.
    let dir = tempfile::tempdir().unwrap();
    let (journal_dir, published, parts) = published_take_fixture(dir.path());
    let recovered = dir.path().join("recovered");
    let lease = acquire_part_lease(&parts[1]).expect("rolled part lease");

    let moved = recover_orphans(&journal_dir, &recovered);
    assert!(
        moved.is_empty(),
        "live-owned take is not recovered: {moved:?}"
    );
    assert!(published.exists(), "published file left alone");
    assert!(manifest_path_for(&parts[0]).exists(), "manifest kept");

    drop(lease);
    let moved = recover_orphans(&journal_dir, &recovered);
    assert_eq!(moved.len(), 1, "once released, the take is recovered");
    assert!(published.exists(), "published original is never moved");
    for part in &parts {
        assert!(!part.exists(), "journal part {} consumed", part.display());
    }
}

#[test]
fn recovery_moves_old_journals_and_skips_live_or_empty_ones() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    let mut crashed = TakeJournal::start(&journal_dir, "Crashed", 8_000).unwrap();
    crashed.sync(&[0.5, 0.5, 0.25, 0.25]);
    let crashed = crashed.close_keep();
    let empty = TakeJournal::start(&journal_dir, "Empty", 8_000)
        .unwrap()
        .close_keep();
    std::fs::write(journal_dir.join("notes.txt"), b"x").unwrap();
    // A journal still held by a live session (OS lock) is skipped
    // even though it is brand new.
    let mut live = TakeJournal::start(&journal_dir, "Live", 8_000).unwrap();
    live.sync(&[0.75, 0.75]);
    let live_path = live.path().to_path_buf();

    let moved = recover_orphans(&journal_dir, &recovered);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].file_name(), crashed.file_name());
    assert_eq!(read(&moved[0]), vec![0.5, 0.5, 0.25, 0.25]);
    assert!(
        !crashed.exists() && !empty.exists(),
        "empty journal deleted"
    );
    assert!(live_path.exists(), "live (locked) journal left alone");
    assert!(journal_dir.join("notes.txt").exists());
    drop(live);
}

/// Writes what a killed process leaves behind: a journal header whose
/// sizes were never patched (crash before the first header update),
/// `frames` stereo float frames, then `torn` bytes of a partial frame.
fn crashed_journal(path: &Path, frames: usize, torn: usize) -> Vec<f32> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 8_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let samples: Vec<f32> = (0..frames * 2).map(|i| i as f32 * 0.001).collect();
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for sample in &samples {
        writer.write_sample(*sample).unwrap();
    }
    writer.finalize().unwrap();
    let mut bytes = std::fs::read(path).unwrap();
    let data_at = bytes
        .windows(4)
        .position(|window| window == b"data")
        .unwrap();
    bytes[data_at + 4..data_at + 8].copy_from_slice(&0_u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&((data_at + 8 - 8) as u32).to_le_bytes());
    bytes.extend(std::iter::repeat_n(0xAB_u8, torn));
    std::fs::write(path, &bytes).unwrap();
    samples
}

#[test]
fn crash_right_after_recording_starts_is_recovered_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    std::fs::create_dir_all(&journal_dir).unwrap();
    // A few frames, header still at 0, and a torn last write.
    let path = journal_dir.join("Vox 1-999.wav");
    let samples = crashed_journal(&path, 37, 5);
    let torn_len = std::fs::metadata(&path).unwrap().len();
    // The dead process's unlocked sidecar is left behind too.
    std::fs::write(path.with_extension("lock"), b"").unwrap();
    let moved = recover_orphans(&journal_dir, &recovered);
    assert_eq!(moved.len(), 1, "a 0-frame header with audio is kept");
    assert_eq!(read(&moved[0]), samples, "every whole frame survives");
    assert!(!path.with_extension("lock").exists());
    assert_eq!(
        std::fs::metadata(&moved[0]).unwrap().len(),
        torn_len - 5,
        "the torn partial frame is cut off"
    );
    // Re-repairing a repaired file changes nothing.
    assert_eq!(repair_wav_header_from_file_len(&moved[0]).unwrap(), 37);
}

#[test]
fn repair_handles_extra_chunks_and_partial_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fact.wav");
    // Hand-built: RIFF, 16-byte PCM fmt (stereo i16, block_align 4),
    // a `fact` chunk, then data with 3 frames + 2 torn bytes and a
    // stale declared size of 4.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&2_u16.to_le_bytes()); // channels
    bytes.extend_from_slice(&8_000_u32.to_le_bytes());
    bytes.extend_from_slice(&32_000_u32.to_le_bytes());
    bytes.extend_from_slice(&4_u16.to_le_bytes()); // block_align
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"fact");
    bytes.extend_from_slice(&4_u32.to_le_bytes());
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&4_u32.to_le_bytes());
    for v in [1_i16, -1, 2, -2, 3, -3] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes.extend_from_slice(&[9, 9]);
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(repair_wav_header_from_file_len(&path).unwrap(), 3);
    let reader = hound::WavReader::open(&path).unwrap();
    assert_eq!(reader.duration(), 3);
    let decoded: Vec<i16> = reader.into_samples().map(Result::unwrap).collect();
    assert_eq!(decoded, vec![1, -1, 2, -2, 3, -3]);
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        bytes.len() as u64 - 2
    );
}

#[test]
fn unreadable_journals_are_left_alone_and_empty_ones_removed() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    std::fs::create_dir_all(&journal_dir).unwrap();
    // Not a WAV we understand: must never be deleted as "empty".
    let garbage = journal_dir.join("Odd 1-1.wav");
    std::fs::write(&garbage, b"RIFX....not a wave file at all").unwrap();
    // Header only, no audio ever written: safe to drop.
    let empty = journal_dir.join("Empty 1-1.wav");
    crashed_journal(&empty, 0, 0);
    assert!(recover_orphans(&journal_dir, &recovered).is_empty());
    assert!(garbage.exists(), "unknown content kept for a manual look");
    assert!(!empty.exists());
}

#[test]
fn recovered_takes_never_overwrite_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    std::fs::create_dir_all(&journal_dir).unwrap();
    std::fs::create_dir_all(&recovered).unwrap();
    let name = "Gtr 1-7.wav";
    std::fs::write(recovered.join(name), b"earlier recovery").unwrap();
    let samples = crashed_journal(&journal_dir.join(name), 10, 0);
    let moved = recover_orphans(&journal_dir, &recovered);
    assert_eq!(moved, vec![recovered.join("Gtr 1-7 (2).wav")]);
    assert_eq!(read(&moved[0]), samples);
    assert_eq!(
        std::fs::read(recovered.join(name)).unwrap(),
        b"earlier recovery"
    );
}

/// A journal whose "writer" is the test: nothing drains the queue
/// until the test receives from `rx`.
fn stalled_journal(dir: &Path) -> (TakeJournal, mpsc::Receiver<Message>) {
    let (tx, rx) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
    let (_err_tx, err_rx) = mpsc::channel::<String>();
    let journal = TakeJournal {
        tx: Some(tx),
        err_rx,
        writer: None,
        shared: std::sync::Arc::new(Shared::default()),
        path: dir.join("q.wav"),
        sent: 0,
        captured: 0,
        dead: false,
        reclaimed: false,
        test_pending: Vec::new(),
        test_cursor: 0,
    };
    (journal, rx)
}

#[test]
fn slow_disk_backpressure_is_byte_bounded_and_loses_nothing() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (mut journal, rx) = stalled_journal(dir.path());
    // An hour-long backlog worth 40 chunks arrives at once: only
    // QUEUE_DEPTH chunks are copied and queued (≤ 4 MiB), the rest
    // stays pending in the take.
    let take: Vec<f32> = (0..40 * CHUNK_SAMPLES).map(|i| i as f32).collect();
    assert!(journal.sync(&take).is_none());
    assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
    assert_eq!(
        journal.shared.in_flight.load(Ordering::Acquire),
        QUEUE_DEPTH
    );
    // A full queue is not an error and copies nothing new.
    assert!(journal.sync(&take).is_none());
    assert_eq!(journal.sent(), QUEUE_DEPTH * CHUNK_SAMPLES);
    // The writer catches up by 3 chunks: exactly 3 more go out.
    for _ in 0..3 {
        let Ok(Message::Append(chunk)) = rx.recv() else {
            panic!("append expected")
        };
        assert_eq!(chunk.len(), CHUNK_SAMPLES);
        journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    assert!(journal.sync(&take).is_none());
    assert_eq!(journal.sent(), (QUEUE_DEPTH + 3) * CHUNK_SAMPLES);
    // Everything eventually arrives, in order.
    let mut received = 3 * CHUNK_SAMPLES;
    while received < take.len() {
        while let Ok(Message::Append(chunk)) = rx.try_recv() {
            assert_eq!(chunk[0], received as f32, "in order, no gap");
            received += chunk.len();
            journal.shared.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        assert!(journal.sync(&take).is_none());
    }
    assert_eq!(journal.sent(), take.len());
    // Writer gone: reported once, nothing claims to be sent.
    drop(rx);
    let mut more = take.clone();
    more.push(1.0);
    assert!(journal.sync(&more).is_some());
    assert!(journal.sync(&more).is_none(), "reported once");
}

#[test]
fn written_and_durable_counters_track_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = TakeJournal::start(dir.path(), "Take", 8_000).unwrap();
    let take = vec![0.25_f32; 3 * CHUNK_SAMPLES + 10];
    assert!(journal.sync(&take).is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while journal.progress().4 < take.len() as u64 {
        assert!(
            std::time::Instant::now() < deadline,
            "writer never caught up"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let (captured, queued, written, patched, durable) = journal.progress();
    assert_eq!(captured, take.len());
    assert_eq!(queued, captured);
    assert_eq!(written, take.len() as u64);
    assert_eq!(patched, written, "every written sample is header-covered");
    assert_eq!(durable, patched, "the idle writer synchronized the take");
    let path = journal.close_keep();
    assert_eq!(read(&path).len(), take.len());
}

#[test]
fn dropping_a_journal_never_waits_for_a_stalled_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (journal, rx) = stalled_journal(dir.path());
    // The test holds the receiver (a writer stuck on a dead disk);
    // dropping the journal must still return at once.
    let started = std::time::Instant::now();
    drop(journal);
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
    drop(rx);
    // A real journal dropped mid-take removes its file on its own.
    let mut journal = TakeJournal::start(dir.path(), "Gone", 8_000).unwrap();
    journal.sync(&vec![0.5; 4 * CHUNK_SAMPLES]);
    let path = journal.path().to_path_buf();
    drop(journal);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while path.exists() || path.with_extension("lock").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "journal not cleaned up"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn writer_failure_is_reported_through_the_take() {
    let dir = tempfile::tempdir().unwrap();
    let (mut journal, rx) = stalled_journal(dir.path());
    // The writer thread dies (disk failure / panic): its receiver goes.
    drop(rx);
    let error = journal.sync(&[0.5, 0.5]);
    assert!(
        error.as_deref().is_some_and(|e| e.contains("journal")),
        "{error:?}"
    );
}

#[test]
fn concurrent_recovery_publishes_every_take_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let recovered = dir.path().join("recovered");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let mut expected = Vec::new();
    for i in 0..12 {
        // Four recoverers race over the same journals.
        let path = journal_dir.join(format!("Vox {i}-1.wav"));
        expected.push(crashed_journal(&path, 3 + i, 0));
    }
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (j, r) = (journal_dir.clone(), recovered.clone());
            std::thread::spawn(move || recover_orphans(&j, &r))
        })
        .collect();
    let mut moved: Vec<PathBuf> = workers
        .into_iter()
        .flat_map(|w| w.join().unwrap())
        .collect();
    moved.sort();
    assert_eq!(moved.len(), 12, "each journal recovered once: {moved:?}");
    let mut lengths: Vec<usize> = moved.iter().map(|p| read(p).len()).collect();
    lengths.sort_unstable();
    let mut want: Vec<usize> = expected.iter().map(Vec::len).collect();
    want.sort_unstable();
    assert_eq!(lengths, want, "no take lost or duplicated");
    let leftovers: Vec<_> = std::fs::read_dir(&journal_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        leftovers.is_empty(),
        "journals and locks cleaned: {leftovers:?}"
    );
}

#[test]
fn temporarily_offline_published_take_keeps_placement_through_retry() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let recovered = dir.path().join("Recovered Takes");
    let drive = dir.path().join("Project Drive");
    let offline = dir.path().join("Drive Offline");
    std::fs::create_dir_all(drive.join("Recordings")).unwrap();
    let (source, mut manifest) = prepared_take_fixture(dir.path());
    manifest.published_path = drive.join("Recordings/Lead.wav");
    manifest.project_path = Some(drive.join("Song.overdaw.json"));
    std::fs::copy(&source, &manifest.published_path).unwrap();
    write_manifest(&source, &manifest).unwrap();
    std::fs::rename(&drive, &offline).unwrap();

    // This pre-existing manifest has no proof that the raw journal and the
    // processed/trimmed published WAV are identical. Preserve the transaction.
    for _ in 0..2 {
        let (found, pending) = recover_orphans_report(&journal, &recovered, &[]);
        assert!(found.is_empty());
        assert_eq!(pending, [manifest.published_path.clone()]);
        assert_eq!(read(&source), PLACED_TAKE_SAMPLES);
        let retained = read_manifest(&manifest_path_for(&source)).expect("placement still durable");
        assert_eq!(retained.track_id, manifest.track_id);
        assert_eq!(retained.start_tick, manifest.start_tick);
        assert_eq!(retained.parts, manifest.parts);
        assert_eq!(retained.published_path, manifest.published_path);
    }
    std::fs::rename(&offline, &drive).unwrap();
    let files = recover_orphans_with_persisted(&journal, &recovered, &[]);
    let [take] = files.as_slice() else {
        panic!("expected exactly one placed take: {files:?}");
    };
    assert_eq!(read(take), PLACED_TAKE_SAMPLES);
    let r = read_manifest(&manifest_path_for(take)).unwrap();
    assert_eq!(r.track_id, manifest.track_id);
    assert_eq!(r.start_tick, manifest.start_tick);
    assert_eq!(r.loop_span, manifest.loop_span);
    assert_eq!(r.take_offsets, manifest.take_offsets);
    assert_eq!(r.project_path, manifest.project_path);
    assert!(manifest.published_path.exists());
    assert!(recover_orphans_with_persisted(&journal, &recovered, &[]).is_empty());
}
