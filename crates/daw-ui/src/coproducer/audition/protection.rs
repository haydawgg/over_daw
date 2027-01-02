//! Compare the saved arrangement and the actual master outside the selected
//! half-open interval. Runs only on the offline audition worker.
use super::*;
use std::path::Path;

fn outside(mut project: Project, [start, end]: [u64; 2]) -> Project {
    // Directions may be staged on opposite sides of a listen or seek. The
    // playback cursor and running flag are not arrangement edits. Keep
    // comparing the actual conductor, loop/punch settings and outside PCM.
    project.transport.playhead_tick = 0;
    project.transport.playing = false;
    // Allocating IDs for new notes inside the selection is harmless.
    project.next_id = 0;
    // Only strip interior points when both bounding points survive.
    // The left value and right value/curve still govern protected audio.
    let project_lane = |lane: &mut daw_core::AutomationLane| {
        if lane.enabled
            && [start, end]
                .into_iter()
                .all(|at| lane.points.binary_search_by_key(&at, |p| p.tick).is_ok())
        {
            lane.points.retain_mut(|point| {
                if point.tick == start {
                    point.curve = 0.;
                }
                point.tick <= start || point.tick >= end
            });
        }
    };
    project_lane(&mut project.master_volume_automation);
    for param in &mut project.master_param_automation {
        project_lane(&mut param.lane);
    }
    let inside = |at: u64, len: u64| at >= start && at < end && at.saturating_add(len) <= end;
    for t in &mut project.tracks {
        project_lane(&mut t.volume_automation);
        project_lane(&mut t.pan_automation);
        for s in &mut t.send_automation {
            project_lane(&mut s.lane);
        }
        for p in &mut t.param_automation {
            project_lane(&mut p.lane);
        }
        t.audio_clips.retain_mut(|c| {
            if inside(c.start_tick, c.length_ticks) {
                return false;
            }
            // Strip strictly in-range fade-in/fade-out on unlooped spanning
            // audio clips (mirroring note/CC stripping on spanning MIDI clips).
            // `compare_audio()` still enforces PCM identity outside the selection.
            if !c.looped && c.start_tick < end && c.end_tick() > start {
                if c.end_tick() <= end
                    && c.fade_out_ticks > 0
                    && c.end_tick()
                        .saturating_add(c.fade_out_offset_ticks)
                        .saturating_sub(c.fade_out_ticks)
                        >= start
                {
                    c.fade_out_ticks = 0;
                    c.fade_out_offset_ticks = 0;
                    c.fade_out_sliced = false;
                    c.fade_out_curve = Default::default();
                }
                if c.start_tick >= start
                    && c.fade_in_ticks > 0
                    && c.start_tick
                        .saturating_sub(c.fade_in_offset_ticks)
                        .saturating_add(c.fade_in_ticks)
                        <= end
                {
                    c.fade_in_ticks = 0;
                    c.fade_in_offset_ticks = 0;
                    c.fade_in_sliced = false;
                    c.fade_in_curve = Default::default();
                }
            }
            true
        });
        t.clips.retain_mut(|c| {
            if inside(c.start_tick, c.length_ticks) {
                return false;
            }
            // An edit in a loop can also change a repetition in a verse.
            if !c.looped
                && c.start_tick < end
                && c.start_tick.saturating_add(c.length_ticks) > start
            {
                let base = c.start_tick;
                c.notes.retain_mut(|n| {
                    let at = base.saturating_add(n.start_tick);
                    if inside(at, n.duration_ticks) {
                        return false;
                    }
                    // An unchanged attack before the selection remains protected,
                    // but its release may move within the selection. Keep the
                    // prefix of the gate; compare_audio still verifies the actual
                    // protected samples, including tails and downstream effects.
                    if at < start && (start..=end).contains(&at.saturating_add(n.duration_ticks)) {
                        n.duration_ticks = start - at;
                    }
                    true
                });
                c.control_events
                    .retain(|e| !inside(base.saturating_add(e.tick), 1));
            }
            true
        });
    }
    project
}

// A generated MIDI variation cannot stand in for an automation edit.
fn automation_changed(a: &Project, b: &Project) -> bool {
    a.master_volume_automation != b.master_volume_automation
        || a.master_param_automation != b.master_param_automation
        || a.tracks.iter().any(|t| {
            b.track(t.id).is_none_or(|other| {
                t.volume_automation != other.volume_automation
                    || t.pan_automation != other.pan_automation
                    || t.send_automation != other.send_automation
                    || t.param_automation != other.param_automation
            })
        })
}

fn compare_audio(
    original: &Path,
    proposed: &Path,
    range: [u64; 2],
    cancel: &AtomicBool,
) -> Result<(), String> {
    compare_audio_within(original, proposed, range, None, cancel)
}

fn compare_audio_within(
    original: &Path,
    proposed: &Path,
    [start, end]: [u64; 2],
    frame_limit: Option<u64>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let open = |path: &Path| {
        let r = hound::WavReader::open(path).map_err(|e| e.to_string())?;
        let spec = r.spec();
        if spec.channels != 2
            || spec.sample_rate != RATE
            || spec.bits_per_sample != 16
            || r.len() == 0
        {
            return Err("Incomplete or unexpected verification render".to_owned());
        }
        Ok(r)
    };
    let mut a = open(original)?;
    let mut b = open(proposed)?;
    let frames = u64::from(a.duration().max(b.duration()));
    let limit = frame_limit.map_or(frames, |l| frames.min(l));
    let mut left = a.samples::<i16>();
    let mut right = b.samples::<i16>();
    for frame in 0..limit {
        if frame % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        for _ in 0..2 {
            // Different song lengths are compared against silence beyond EOF.
            let x = left
                .next()
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or(0);
            let y = right
                .next()
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or(0);
            if x != y && !(start..end).contains(&frame) {
                return Err(format!(
                    "Audio changes {} the selection at {:.3} s. {}",
                    if frame < start { "before" } else { "after" },
                    frame as f64 / f64::from(RATE),
                    if frame < start {
                        "Limiter or effect lookahead can affect earlier samples. Choose an earlier review start to include them."
                    } else {
                        "Check note releases, effects and drum tails."
                    }
                ));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Verdict {
    pub captured: Option<(Arc<DecodedAudio>, Value)>,
    pub intent: Value,
    pub blocked: Option<String>,
    pub repair: Option<daw_mcp::tools::DirectionRepair>,
}

fn uses_builtin_drums(track: &daw_core::Track) -> bool {
    track
        .clap_instrument
        .as_ref()
        .is_some_and(|cfg| cfg.plugin_id == "org.overdaw.drums" && !cfg.bypassed)
}

// Restore the original project, transplanting only selected MIDI events.
// Never move a repeated phrase, a take or a pattern away from its source.
fn salvage(
    base: &Project,
    proposal: &Project,
    [start, end]: [u64; 2],
    guard: u64,
    restore_drums: bool,
    remap: &mut daw_mcp::tools::NoteRemap,
) -> Project {
    let mut result = base.clone();
    let cutoff = end.saturating_sub(guard);
    for t in &base.tracks {
        // OverDAW Drums shares a noise generator across voices. A different
        // hit count can change every later snare, even after the tail ends.
        if t.is_frozen() || (restore_drums && uses_builtin_drums(t)) {
            continue;
        }
        // A newly written hook may share a batch with an unsafe mix move.
        // Recreate plain MIDI on the existing track with fresh project IDs.
        if let Some(proposed) = proposal.track(t.id) {
            for c in &proposed.clips {
                if c.start_tick < start
                    || c.start_tick.saturating_add(c.length_ticks) > end
                    || c.muted
                    || c.looped
                    || c.pattern.is_some()
                    || !c.takes.is_empty()
                    || !c.control_events.is_empty()
                    || base.clip(t.id, c.id).is_some()
                {
                    continue;
                }
                let mut notes: Vec<_> = c
                    .notes
                    .iter()
                    .copied()
                    .filter(|n| {
                        c.start_tick
                            .saturating_add(n.start_tick)
                            .saturating_add(n.duration_ticks)
                            <= cutoff
                    })
                    .collect();
                if notes.is_empty() {
                    continue;
                }
                if let Some(id) = result.add_clip(t.id, &c.name, c.start_tick, c.length_ticks) {
                    for n in &mut notes {
                        let old = n.id;
                        n.id = result.allocate_id();
                        remap.copied(t.id, c.id, old, id, n.id);
                    }
                    if let Some(clip) = result.clip_mut(t.id, id) {
                        clip.notes = notes;
                    }
                }
            }
        }
        for c in &t.clips {
            if c.looped
                || c.pattern.is_some()
                || !c.takes.is_empty()
                || c.start_tick >= cutoff
                || c.start_tick.saturating_add(c.length_ticks) <= start
            {
                continue;
            }
            let Some(other) = proposal.clip(t.id, c.id) else {
                continue;
            };
            if c.start_tick != other.start_tick
                || c.length_ticks != other.length_ticks
                || c.notes == other.notes
            {
                continue;
            }
            let inside = |n: &daw_core::MidiNote| {
                let at = c.start_tick.saturating_add(n.start_tick);
                at >= start && at.saturating_add(n.duration_ticks.max(1)) <= cutoff
            };
            let mut notes: Vec<_> = c.notes.iter().copied().filter(|n| !inside(n)).collect();
            for n in other.notes.iter().filter(|n| inside(n)) {
                let mut note = *n;
                note.id = result.allocate_id();
                remap.copied(t.id, c.id, n.id, c.id, note.id);
                notes.push(note);
            }
            notes.sort_by_key(|n| n.start_tick);
            if let Some(clip) = result.clip_mut(t.id, c.id) {
                clip.notes = notes;
            }
        }
    }
    result
}

// Keep the number of triggers per drum voice so the shared noise source
// can return to the same state at the verse. Spread surplus proposed hits
// across the available slots. Use ghost notes to fill a sparser pattern.
// This is only a candidate: the full-song bounce is still mandatory.
fn fit_kit(
    base: &Project,
    proposal: &Project,
    range: [u64; 2],
    anchor_kick: bool,
    remap: &mut daw_mcp::tools::NoteRemap,
) -> Project {
    let guard = 2 * u64::from(daw_core::PPQ);
    let cutoff = range[1].saturating_sub(guard);
    let mut result = salvage(base, proposal, range, guard, true, remap);
    for t in &mut result.tracks {
        if !uses_builtin_drums(t) || t.is_frozen() || t.muted {
            continue;
        }
        let track_id = t.id;
        for c in &mut t.clips {
            let Some(other) = proposal.clip(track_id, c.id) else {
                continue;
            };
            if c.muted
                || c.looped
                || c.pattern.is_some()
                || !c.takes.is_empty()
                || c.start_tick != other.start_tick
                || c.length_ticks != other.length_ticks
                || c.notes == other.notes
            {
                continue;
            }
            let start = c.start_tick;
            let inside = |n: &&daw_core::MidiNote| {
                start.saturating_add(n.start_tick) >= range[0]
                    && start.saturating_add(n.end_tick()) <= cutoff
            };
            let mut lanes = std::collections::BTreeMap::<_, (Vec<_>, Vec<_>)>::new();
            for (index, n) in c.notes.iter().enumerate() {
                if inside(&n) {
                    lanes.entry((n.pitch, n.channel)).or_default().0.push(index);
                }
            }
            for n in other.notes.iter().filter(inside) {
                lanes.entry((n.pitch, n.channel)).or_default().1.push(*n);
            }
            for ((pitch, _), (mut slots, mut hits)) in lanes {
                // Re-triggering a long kick early changes how many noise samples it consumes.
                if anchor_kick && matches!(pitch, 35 | 36) {
                    continue;
                }
                if hits.is_empty() || slots.is_empty() {
                    continue;
                }
                hits.sort_by_key(|n| n.start_tick);
                slots.sort_by_key(|&index| c.notes[index].start_tick);
                let count = slots.len();
                if hits.len() < count {
                    // Prefer the furthest empty slots, preserving the proposed accents.
                    let mut extras: Vec<_> = slots.iter().map(|&index| c.notes[index]).collect();
                    extras.sort_by_cached_key(|n| {
                        let i = hits.partition_point(|h| h.start_tick < n.start_tick);
                        let gap = hits[i.saturating_sub(1)..(i + 1).min(hits.len())]
                            .iter()
                            .map(|h| h.start_tick.abs_diff(n.start_tick))
                            .min()
                            .unwrap_or(0);
                        std::cmp::Reverse(gap)
                    });
                    for mut n in extras.into_iter().take(count - hits.len()) {
                        n.velocity = (n.velocity / 4).max(1);
                        hits.push(n);
                    }
                    hits.sort_by_key(|n| n.start_tick);
                }
                for (i, index) in slots.into_iter().enumerate() {
                    let mut n = hits[i * hits.len() / count];
                    remap.copied(track_id, c.id, n.id, c.id, c.notes[index].id);
                    n.id = c.notes[index].id;
                    c.notes[index] = n;
                }
            }
            c.notes.sort_by_key(|n| n.start_tick);
        }
    }
    result
}

// For a requested rhythm change, try delaying alternate attacks while
// leaving releases and the final beat intact. Move a chord as a unit.
fn syncopate(project: &Project, track: u64, [start, end]: [u64; 2]) -> Option<Project> {
    let mut candidate = project.clone();
    let t = candidate.track_mut(track)?;
    if t.is_frozen() || t.muted {
        return None;
    }
    let cutoff = end.saturating_sub(u64::from(daw_core::PPQ));
    let delay = u64::from(daw_core::PPQ) / 6;
    let mut moved = 0;
    for c in &mut t.clips {
        if c.muted
            || c.looped
            || c.pattern.is_some()
            || !c.takes.is_empty()
            || !c.control_events.is_empty()
        {
            continue;
        }
        let mut onsets = std::collections::BTreeMap::new();
        for n in &c.notes {
            let at = c.start_tick.saturating_add(n.start_tick);
            if at >= start && at < cutoff {
                let eligible = n.duration_ticks > delay * 2
                    && c.start_tick.saturating_add(n.end_tick()) <= cutoff;
                *onsets.entry(n.start_tick).or_insert(true) &= eligible;
            }
        }
        let delayed: std::collections::BTreeSet<_> = onsets
            .into_iter()
            .skip(1)
            .step_by(2)
            .filter_map(|(at, ok)| ok.then_some(at))
            .collect();
        moved += delayed.len();
        for n in &mut c.notes {
            if delayed.contains(&n.start_tick) {
                n.start_tick += delay;
                n.duration_ticks -= delay;
            }
        }
        c.notes.sort_by_key(|n| n.start_tick);
    }
    (moved >= 2).then_some(candidate)
}

// Last resort: a new phrase using the song's own rhythm and pitches, with
// a different articulation for each slot. Keep the ending intact, and leave
// every track the proposal did not touch alone.
fn variation(
    base: &Project,
    [start, end]: [u64; 2],
    style: usize,
    touched: impl Fn(u64) -> bool,
) -> Option<(Project, String)> {
    let mut result = base.clone();
    let cutoff = end.saturating_sub(((end - start) / 4).min(u64::from(daw_core::PPQ)));
    for t in &mut result.tracks {
        if t.muted || t.is_frozen() || !touched(t.id) {
            continue;
        }
        let name = t.name.clone();
        for c in &mut t.clips {
            if c.muted || c.looped || c.pattern.is_some() || !c.takes.is_empty() {
                continue;
            }
            let mut count = 0;
            for n in &mut c.notes {
                let at = c.start_tick.saturating_add(n.start_tick);
                if at < start
                    || at.saturating_add(n.duration_ticks) > cutoff
                    || n.duration_ticks < 8
                {
                    continue;
                }
                match style % 4 {
                    0 => {
                        n.duration_ticks /= 2;
                        n.velocity = n.velocity.saturating_add(10).min(127);
                    }
                    1 => {
                        let delay = n.duration_ticks.min(320) / 2;
                        n.start_tick += delay;
                        n.duration_ticks -= delay;
                    }
                    2 => {
                        n.velocity = if count % 2 == 0 {
                            n.velocity.saturating_add(14).min(127)
                        } else {
                            (n.velocity - n.velocity / 4).max(1)
                        };
                        n.duration_ticks -= n.duration_ticks / 4;
                    }
                    _ => {
                        n.duration_ticks /= 3;
                        n.velocity = n.velocity.saturating_sub(18).max(1);
                    }
                }
                count += 1;
            }
            if count > 0 {
                c.notes.sort_by_key(|n| n.start_tick);
                let style = [
                    "short, accented notes",
                    "delayed attacks",
                    "alternating accents",
                    "soft staccato",
                ][style % 4];
                return Some((result, format!("New variation on {name} with {style}.")));
            }
        }
    }
    // For audio-only arrangements, shape a contained clip without editing
    // the source file, changing routing or touching a shared automation lane.
    for t in &mut result.tracks {
        if t.muted || t.is_frozen() || !touched(t.id) {
            continue;
        }
        let name = t.name.clone();
        for c in &mut t.audio_clips {
            if c.muted || c.start_tick < start || c.end_tick() > end || c.length_ticks < 8 {
                continue;
            }
            let length = (c.length_ticks / 4).min(u64::from(daw_core::PPQ));
            let (attack, release, shape) = match style % 4 {
                0 => (length, 0, "a gradual entrance"),
                1 => (0, length, "a longer release fade"),
                2 => (length / 2, length / 2, "softened edges"),
                _ => (length, length, "a swell"),
            };
            let previous = (c.fade_in_ticks, c.fade_out_ticks);
            c.fade_in_ticks = c.fade_in_ticks.max(attack);
            c.fade_out_ticks = c.fade_out_ticks.max(release);
            c.clamp_fades();
            if previous != (c.fade_in_ticks, c.fade_out_ticks) {
                return Some((
                    result,
                    format!("New audio variation on {name} with {shape}."),
                ));
            }
        }
    }
    None
}

// Compare only the selected PCM frames. Different file lengths and WAV
// metadata must not count as distinct musical alternatives.
fn excerpt(path: &Path, [start, end]: [u64; 2]) -> Result<Vec<i16>, String> {
    let mut r = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let count = ((end - start) * 2) as usize;
    let mut data = Vec::with_capacity(count);
    if start < u64::from(r.duration()) {
        r.seek(start as u32).map_err(|e| e.to_string())?;
        for sample in r.samples::<i16>().take(count) {
            data.push(sample.map_err(|e| e.to_string())?);
        }
    }
    data.resize(count, 0);
    Ok(data)
}

// Compare both channels at the same precision as the verse guard, leaving
// unquantized samples for the loudness meter and listening controls.
fn matches_guard(audio: &DecodedAudio, pcm: &[i16]) -> bool {
    audio
        .left_slice()
        .iter()
        .zip(audio.right_slice())
        .flat_map(|(&l, &r)| [l, r])
        .map(|x| daw_engine::export::quantize_pcm16(x, 1., None))
        .eq(pcm.iter().copied())
}

pub(super) fn verify(
    projects: &mut [Project],
    briefs: &[critique::Brief],
    range: [u64; 2],
    origin: Option<PathBuf>,
    dir: &Path,
    cancel: &AtomicBool,
    render: &(impl Fn(McpBounce, &AtomicBool) -> Result<Value, String> + Sync),
) -> Result<Vec<Verdict>, String> {
    let base = projects[0].clone();
    let baseline = outside(base.clone(), range);
    let original_phrase = critique::Phrase::read(&base, range);
    let intents: Vec<_> = briefs
        .iter()
        .map(|b| critique::Intent::new(b, range))
        .collect();
    let samples = range.map(|tick| base.tempo_map().tick_to_sample(tick, RATE));
    let mut verdicts: Vec<_> = (0..projects.len()).map(|_| Verdict::default()).collect();
    let bounce = |p: &Project, path: &Path| -> Result<_, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let mut args = json!({"output_path":path,"range":"song","format":"pcm16","sample_rate":RATE,"tail_secs":0.5,"analyze_tracks":false});
        // A loop extending beyond the song needs its own playback render.
        // Never substitute the stopped transport's release tail for that loop.
        if !cache::reproducible(p) && range[1] <= daw_engine::ExportRange::FullSong.bounds(p).1 {
            args["capture_frames"] = json!(samples);
        }
        let report = render(
            McpBounce {
                project: p.clone(),
                origin: origin.clone(),
                args: args.as_object().unwrap().clone(),
            },
            cancel,
        )?;
        if report["partial"] != false || report["latency_capped"] == true {
            return Err(
                "Cannot verify the full song. Check missing media and plug-in latency.".into(),
            );
        }
        if report["captured"] != true {
            return Ok(None);
        }
        let audio = daw_engine::audio_file::decode_audio_file_limited(
            &path.with_extension("preview.wav"),
            MAX_FRAMES,
        )
        .map_err(|e| e.to_string())?;
        if audio.sample_rate != RATE
            || audio.frame_count() as u64 != samples[1] - samples[0]
            || report["frames"].as_u64()
                != Some(u64::from(
                    hound::WavReader::open(path)
                        .map_err(|e| e.to_string())?
                        .duration(),
                ))
            || !matches_guard(&audio, &excerpt(path, samples)?)
        {
            return Err("Preview audio does not match the full-song render.".into());
        }
        let _ = std::fs::remove_file(path.with_extension("preview.wav"));
        Ok(Some((audio, report["mix"].clone())))
    };
    let original = dir.join("check-0.wav");
    let mut needs_restore = vec![false; projects.len()];
    let mut jobs = vec![(Some(0), &base, original.clone())];
    // Verify all originals first so a repair never displaces a good option.
    for (i, p) in projects.iter().enumerate().skip(1) {
        let phrase = critique::Phrase::read(p, range);
        verdicts[i].intent = intents[i - 1].report(&original_phrase, &phrase);
        if let Err(reason) = intents[i - 1].check(&original_phrase, &phrase) {
            verdicts[i].blocked = Some(reason);
            continue;
        }
        if outside(p.clone(), range) != baseline {
            needs_restore[i] = true;
            verdicts[i].blocked = Some("Project data changes outside the selection.".into());
            continue;
        }
        jobs.push((Some(i), p, dir.join(format!("check-{i}.wav"))));
        if let Some((parent, _)) = &briefs[i - 1].locked_parent {
            jobs.push((None, parent, dir.join(format!("locked-parent-{i}.wav"))));
        }
    }
    // Independent supervised processes can overlap. Adjudicate duplicates,
    // repairs and locked ranges strictly in the original direction order.
    for chunk in jobs.chunks(worker_limit(projects)) {
        let batch = ordered(chunk, |(_, p, path)| bounce(p, path))?;
        for ((index, _, _), output) in chunk.iter().zip(batch) {
            if let Some(i) = *index {
                verdicts[i].captured = output;
            }
        }
    }
    let song_end_limit = |a: &Project, b: &Project, sel_end_tick: u64| -> Option<u64> {
        let end_tick = daw_engine::ExportRange::FullSong
            .bounds(a)
            .1
            .max(daw_engine::ExportRange::FullSong.bounds(b).1);
        (end_tick > 0 && sel_end_tick >= end_tick).then(|| {
            a.tempo_map()
                .tick_to_sample(end_tick, RATE)
                .max(b.tempo_map().tick_to_sample(end_tick, RATE))
        })
    };
    let mut accepted = vec![excerpt(&original, samples)?];
    for (index, _, path) in jobs.into_iter().skip(1) {
        let Some(i) = index else {
            continue;
        };
        let limit = song_end_limit(&base, &projects[i], range[1]);
        verdicts[i].blocked = compare_audio_within(&original, &path, samples, limit, cancel).err();
        if let Some((parent, edit)) = &briefs[i - 1].locked_parent {
            let previous = dir.join(format!("locked-parent-{i}.wav"));
            let frames = edit.map(|tick| base.tempo_map().tick_to_sample(tick, RATE));
            let edit_limit = song_end_limit(parent, &projects[i], edit[1]);
            if let Err(reason) = compare_audio_within(&previous, &path, frames, edit_limit, cancel)
            {
                verdicts[i].blocked = Some(format!("Locked bars changed. {reason}"));
            } else if excerpt(&previous, frames)? == excerpt(&path, frames)? {
                verdicts[i].blocked =
                    Some("The revision sounds identical inside the selected bars.".into());
            }
            let _ = std::fs::remove_file(previous);
        }
        if verdicts[i].blocked.is_none() {
            let pcm = excerpt(&path, samples)?;
            if pcm.iter().all(|&x| x == 0) || accepted.contains(&pcm) {
                verdicts[i].blocked =
                    Some("The selected passage is silent or duplicates another version.".into());
            } else {
                accepted.push(pcm);
            }
        }
        let _ = std::fs::remove_file(path);
    }
    for i in 1..projects.len() {
        let Some(reason) = verdicts[i].blocked.clone() else {
            continue;
        };
        if automation_changed(&base, &projects[i])
            || briefs[i - 1].exact
            || verdicts[i].intent["preserved"] == false
        {
            continue;
        }
        // A repair can only rework notes the proposal wrote. A mix, device or
        // audio change stays blocked with its reason: notes cannot stand in for it.
        let rewritten: Vec<u64> = base
            .tracks
            .iter()
            .filter(|t| {
                projects[i]
                    .track(t.id)
                    .is_some_and(|other| other.clips != t.clips)
            })
            .map(|t| t.id)
            .collect();
        if rewritten.is_empty() {
            continue;
        }
        let changed_kit = base.tracks.iter().any(|t| {
            uses_builtin_drums(t)
                && projects[i]
                    .track(t.id)
                    .is_some_and(|other| other.clips != t.clips)
        });
        // Re-transplanting an already local MIDI edit repeats the failed bounce.
        for attempt in usize::from(!needs_restore[i])..8 {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            let mut remap = Default::default();
            let (mut candidate, description) = match attempt {
                0 | 1 => {
                    let guard = attempt as u64 * u64::from(daw_core::PPQ);
                    let p = salvage(&base, &projects[i], range, guard, false, &mut remap);
                    let message = if attempt == 0 {
                        "Restored the original outside the selection and kept only in-range MIDI edits."
                    } else {
                        "Restored the ending and kept earlier MIDI edits."
                    };
                    (p, message.to_owned())
                }
                2 | 3 if changed_kit => {
                    let message = if attempt == 2 {
                        "Adapted the proposed drum groove to the original hit count and restored the last two beats."
                    } else {
                        "Kept the original kick, adapted the other drum hits and restored the last two beats."
                    };
                    (
                        fit_kit(&base, &projects[i], range, attempt == 3, &mut remap),
                        message.to_owned(),
                    )
                }
                2 | 3 => continue,
                _ => match variation(&base, range, i - 1 + attempt - 4, |id| {
                    rewritten.contains(&id)
                }) {
                    Some(v) => v,
                    None => continue,
                },
            };
            candidate.normalize_derived_state();
            if candidate == base
                || candidate.edit_budget_error(&base).is_err()
                || outside(candidate.clone(), range) != baseline
                || !briefs[i - 1].preserve.allows(&base, &candidate)
            {
                continue;
            }
            let phrase = critique::Phrase::read(&candidate, range);
            if intents[i - 1].check(&original_phrase, &phrase).is_err() {
                verdicts[i].blocked = Some(format!(
                    "{reason} No safe repair kept the requested parts. Revise the ending or groove."
                ));
                continue;
            }
            let path = dir.join(format!("repair-{i}-{attempt}.wav"));
            let captured = bounce(&candidate, &path)?;
            let repair_limit = song_end_limit(&base, &candidate, range[1]);
            if compare_audio_within(&original, &path, samples, repair_limit, cancel).is_err() {
                let _ = std::fs::remove_file(path);
                continue;
            }
            let pcm = excerpt(&path, samples)?;
            if pcm.iter().all(|&x| x == 0) || accepted.contains(&pcm) {
                let _ = std::fs::remove_file(path);
                continue;
            }
            let repair = daw_mcp::tools::DirectionRepair::new(
                &base,
                candidate.clone(),
                format!("{description} Rechecked after: {reason}"),
            )?
            .with_remap(remap);
            projects[i] = candidate;
            verdicts[i] = Verdict {
                captured,
                intent: intents[i - 1].report(&original_phrase, &phrase),
                blocked: None,
                repair: Some(repair),
            };
            accepted.push(pcm);
            let _ = std::fs::remove_file(path);
            break;
        }
    }
    // Only reinterpret an explicitly requested rhythm. Intentional dynamic
    // comparisons stay intact. If no safe improvement works, keep the warning.
    let mut phrases: Vec<_> = projects
        .iter()
        .map(|p| critique::Phrase::read(p, range))
        .collect();
    for i in 2..projects.len() {
        if automation_changed(&base, &projects[i])
            || briefs[i - 1].exact
            || verdicts[i].blocked.is_some()
            || verdicts[i].repair.is_some()
        {
            continue;
        }
        let Some(goal) = briefs[i - 1]
            .goals
            .iter()
            .find(|g| g.goal == daw_mcp::tools::MusicalGoal::Rhythm)
        else {
            continue;
        };
        let score = |p: &critique::Phrase, j| {
            critique::contrast(&original_phrase, p, &phrases[j], &[], &[]).score
        };
        if !(1..i).any(|j| verdicts[j].blocked.is_none() && score(&phrases[i], j) < 12) {
            continue;
        }
        let Some(mut candidate) = syncopate(&projects[i], goal.track, range) else {
            continue;
        };
        candidate.normalize_derived_state();
        let phrase = critique::Phrase::read(&candidate, range);
        if (1..projects.len())
            .any(|j| i != j && verdicts[j].blocked.is_none() && score(&phrase, j) < 15)
            || candidate.edit_budget_error(&base).is_err()
            || outside(candidate.clone(), range) != baseline
            || !briefs[i - 1].preserve.allows(&base, &candidate)
            || intents[i - 1].check(&original_phrase, &phrase).is_err()
        {
            continue;
        }
        let path = dir.join(format!("contrast-{i}.wav"));
        let captured = bounce(&candidate, &path)?;
        if compare_audio(&original, &path, samples, cancel).is_err() {
            continue;
        }
        let pcm = excerpt(&path, samples)?;
        if pcm.iter().all(|&x| x == 0) || accepted.contains(&pcm) {
            continue;
        }
        let repair = daw_mcp::tools::DirectionRepair::new(
            &base,
            candidate.clone(),
            format!(
                "Delayed alternate attacks on track {} for rhythmic contrast. Rechecked the requested goals and protected audio.",
                goal.track
            ),
        )?;
        projects[i] = candidate;
        verdicts[i].captured = captured;
        verdicts[i].repair = Some(repair);
        verdicts[i].intent = intents[i - 1].report(&original_phrase, &phrase);
        phrases[i] = phrase;
        accepted.push(pcm);
    }
    Ok(verdicts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similar_rhythm_options_are_refined_and_reverified_before_replacement() {
        use daw_mcp::tools::{MusicalGoal, MusicalIntent};
        let mut base = Project::default();
        let track = base.add_track("Lead").unwrap();
        let clip = base.add_clip(track, "Hook", 0, 7680).unwrap();
        let mut projects = vec![base.clone()];
        let mut briefs = Vec::new();
        for (letter, velocity) in [('A', 80), ('B', 81)] {
            let mut p = base.clone();
            for i in 0..6 {
                p.add_note(track, clip, 60, velocity, i * 960, 600).unwrap();
            }
            briefs.push(critique::Brief {
                focus: None,
                combination: false,
                locked_parent: None,
                exact: false,
                letter,
                preserve: Default::default(),
                goals: vec![MusicalIntent {
                    track,
                    goal: MusicalGoal::Rhythm,
                }],
                proposal: p.clone(),
            });
            projects.push(p);
        }
        let dir = tempfile::tempdir().unwrap();
        let verdicts = verify(
            &mut projects,
            &briefs,
            [0, 7680],
            None,
            dir.path(),
            &AtomicBool::new(false),
            &|job, _| daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args),
        )
        .unwrap();
        assert!(verdicts[1].repair.is_none());
        assert!(verdicts[2].repair.is_some(), "{:?}", verdicts[2].blocked);
        assert!(verdicts[2].blocked.is_none());
        assert_eq!(verdicts[2].intent["preserved"], true);
        assert_eq!(
            projects[2].clip(track, clip).unwrap().notes[1].start_tick,
            1120
        );
    }

    #[test]
    fn review_directions_staged_at_different_play_positions_preserve_the_same_bars() {
        let mut original = Project::default();
        let track = original.add_track("Rain on brass").unwrap();
        let clip = original.add_clip(track, "Eight bars", 0, 26_880).unwrap();
        original.add_note(track, clip, 67, 79, 0, 355).unwrap();
        original.add_note(track, clip, 65, 87, 6792, 490).unwrap();
        let range = [6720, 13_440];
        let baseline = outside(original.clone(), range);
        let mut direction = original;
        // Only the second attack changes; listening between proposing A and B
        // does not alter the arrangement or the protected master.
        direction.clip_mut(track, clip).unwrap().notes[1].velocity = 53;
        direction.transport.playhead_tick = 17_740;
        direction.transport.playing = true;
        assert!(outside(direction.clone(), range) == baseline);
        // The conductor and notes in the first bar remain protected.
        let mut changed_tempo = direction.clone();
        changed_tempo.transport.bpm += 1.0;
        assert!(outside(changed_tempo, range) != baseline);
        direction.clip_mut(track, clip).unwrap().notes[0].velocity = 42;
        assert!(outside(direction, range) != baseline);
    }

    #[test]
    fn protected_note_attack_allows_only_its_in_range_release_to_move() {
        let mut p = Project::default();
        let track = p.add_track("Held glass").unwrap();
        let clip = p.add_clip(track, "Verse", 960, 24_000).unwrap();
        p.add_note(track, clip, 70, 93, 5000, 3600).unwrap();
        let range = [8000, 12_000];
        let project_with = |duration, velocity, looped| {
            let mut edit = p.clone();
            let c = edit.clip_mut(track, clip).unwrap();
            c.looped = looped;
            c.notes[0].duration_ticks = duration;
            c.notes[0].velocity = velocity;
            edit
        };
        let original = outside(p.clone(), range);
        for end in [8000, 8400, 10_400, 12_000] {
            assert_eq!(
                original,
                outside(project_with(end - 5960, 93, false), range)
            );
        }
        for end in [7999, 12_001] {
            assert_ne!(
                original,
                outside(project_with(end - 5960, 93, false), range)
            );
        }
        assert_ne!(original, outside(project_with(3600, 75, false), range));
        assert_ne!(
            outside(project_with(3600, 93, true), range),
            outside(project_with(4100, 93, true), range)
        );
    }

    #[test]
    fn only_pinned_automation_can_be_local_and_midi_repair_cannot_replace_it() {
        let mut p = Project::demo_4bar();
        let lane = &mut p.tracks[0].volume_automation;
        lane.enabled = true;
        for tick in [0, 3840, 6720, 7680, 11520] {
            lane.insert_point(tick, 0.45);
        }
        let range = [3840, 7680];
        let mut edit = p.clone();
        edit.tracks[0].volume_automation.insert_point(4800, 0.1);
        assert!(automation_changed(&p, &edit));
        assert_eq!(outside(p.clone(), range), outside(edit.clone(), range));
        edit.tracks[0].volume_automation.insert_point(3840, 0.2);
        assert_ne!(outside(p, range), outside(edit, range));
    }

    #[test]
    fn groove_repair_can_anchor_kicks_without_discarding_new_snare_timing() {
        let mut base = Project::default();
        let kit = base.add_track("Kit").unwrap();
        base.track_mut(kit).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: "org.overdaw.drums".into(),
            ..Default::default()
        });
        let clip = base.add_clip(kit, "Beat", 0, 7680).unwrap();
        for (at, pitch) in [(0, 36), (960, 38), (2880, 38), (6720, 38)] {
            base.add_note(kit, clip, pitch, 85, at, 120).unwrap();
        }
        let mut proposal = base.clone();
        let notes = &mut proposal.clip_mut(kit, clip).unwrap().notes;
        notes.retain(|n| n.start_tick != 2880);
        notes[0].start_tick = 480;
        notes[1].start_tick = 1920;
        notes[2].velocity = 100;
        let fixed = fit_kit(&base, &proposal, [0, 7680], true, &mut Default::default());
        let n = &fixed.clip(kit, clip).unwrap().notes;
        assert_eq!(n.len(), 4);
        assert_eq!(n[0].start_tick, 0);
        assert_eq!(n[3].velocity, 85);
        assert!(
            n.iter()
                .any(|hit| hit.pitch == 38 && hit.start_tick == 1920)
        );
        assert!(n.iter().any(|hit| hit.pitch == 38 && hit.velocity < 30));
    }

    #[test]
    fn drum_repair_preserves_the_new_hook_and_only_restores_the_requested_ending() {
        let mut base = Project::default();
        let kit = base.add_track("Percussion").unwrap();
        base.track_mut(kit).unwrap().clap_instrument = Some(daw_core::ClapPluginConfig {
            plugin_id: "org.overdaw.drums".into(),
            ..Default::default()
        });
        let lead = base.add_track("Lead").unwrap();
        let drums = base.add_clip(kit, "Beat", 0, 3840).unwrap();
        let hook = base.add_clip(lead, "Hook", 0, 3840).unwrap();
        base.add_note(kit, drums, 36, 88, 0, 120).unwrap();
        base.add_note(lead, hook, 60, 88, 2880, 240).unwrap();
        let mut proposal = base.clone();
        proposal.add_note(kit, drums, 42, 80, 480, 120).unwrap();
        proposal.add_note(lead, hook, 72, 90, 480, 240).unwrap();
        proposal
            .clip_mut(lead, hook)
            .unwrap()
            .notes
            .iter_mut()
            .find(|n| n.pitch == 60)
            .unwrap()
            .pitch = 67;
        for (guard, ending) in [(0, 67), (1920, 60)] {
            let fixed = salvage(
                &base,
                &proposal,
                [0, 3840],
                guard,
                true,
                &mut Default::default(),
            );
            assert_eq!(fixed.track(kit), base.track(kit));
            let notes = &fixed.clip(lead, hook).unwrap().notes;
            assert_eq!(
                notes.iter().map(|n| n.pitch).collect::<Vec<_>>(),
                [72, ending]
            );
        }
    }

    #[test]
    fn audio_only_repairs_are_distinct_and_keep_the_verse_and_source() {
        let mut base = Project::default();
        base.tracks.clear();
        let track = base.add_track("Audio").unwrap();
        let verse = base
            .add_audio_clip(track, "Verse", "source.wav", 0, 3840)
            .unwrap();
        let hook = base
            .add_audio_clip(track, "Hook", "source.wav", 3840, 3840)
            .unwrap();
        let range = [3840, 7680];
        let mut fades = std::collections::HashSet::new();
        for style in 0..4 {
            let (candidate, _) = variation(&base, range, style, |_| true).unwrap();
            assert_eq!(
                candidate.audio_clip(track, verse),
                base.audio_clip(track, verse)
            );
            let c = candidate.audio_clip(track, hook).unwrap();
            assert_eq!(c.file_path, "source.wav");
            assert!(fades.insert((c.fade_in_ticks, c.fade_out_ticks)));
            assert_eq!(outside(candidate, range), outside(base.clone(), range));
        }
        assert!(variation(&base, [3840, 5760], 0, |_| true).is_none());
    }

    #[test]
    fn unrepairable_silence_stays_blocked_without_swapping_in_an_empty_preview() {
        let mut base = Project::default();
        let t = base.add_track("Silent").unwrap();
        let c = base.add_clip(t, "Hook", 0, 3840).unwrap();
        base.add_note(t, c, 64, 88, 0, 480).unwrap();
        let mut projects = vec![base.clone(), base.clone()];
        let dir = tempfile::tempdir().unwrap();
        let result = verify(
            &mut projects,
            &[critique::Brief {
                focus: None,
                combination: false,
                locked_parent: None,
                exact: false,
                letter: 'A',
                goals: vec![],
                preserve: Default::default(),
                proposal: base.clone(),
            }],
            [0, 3840],
            None,
            dir.path(),
            &AtomicBool::new(false),
            &|job, _| {
                let mut w = hound::WavWriter::create(
                    job.args["output_path"].as_str().unwrap(),
                    hound::WavSpec {
                        channels: 2,
                        sample_rate: RATE,
                        bits_per_sample: 16,
                        sample_format: hound::SampleFormat::Int,
                    },
                )
                .unwrap();
                w.write_sample(0i16).unwrap();
                w.write_sample(0i16).unwrap();
                w.finalize().unwrap();
                Ok(json!({"partial":false}))
            },
        )
        .unwrap();
        assert!(result[1].blocked.is_some());
        assert!(result[1].repair.is_none());
        assert_eq!(projects[1], base);
    }

    #[test]
    fn spanning_clip_keeps_muted_verse_and_cross_boundary_notes_protected() {
        let mut p = Project::default();
        let t = p.add_track("Verse and hook").unwrap();
        let c = p.add_clip(t, "Song", 0, 11520).unwrap();
        p.add_note(t, c, 60, 90, 0, 480).unwrap();
        p.add_note(t, c, 62, 90, 3840, 480).unwrap();
        p.add_note(t, c, 64, 90, 7600, 480).unwrap();
        p.track_mut(t).unwrap().muted = true;
        let range = [3840, 7680];
        for index in 0..3 {
            let mut edited = p.clone();
            edited.track_mut(t).unwrap().clips[0].notes[index].velocity = 32;
            assert_eq!(
                outside(p.clone(), range) == outside(edited, range),
                index == 1
            );
        }
    }

    #[test]
    fn audio_guard_compares_both_channels_up_to_and_after_the_selection() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, index: usize| {
            let path = dir.path().join(name);
            let mut w = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: RATE,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..12 {
                w.write_sample(i16::from(i == index)).unwrap();
            }
            w.finalize().unwrap();
            path
        };
        let reference = write("reference.wav", 12);
        for i in 0..12 {
            let candidate = write("candidate.wav", i);
            assert_eq!(
                compare_audio(&reference, &candidate, [2, 4], &AtomicBool::new(false)).is_ok(),
                (4..8).contains(&i)
            );
        }
    }

    #[test]
    fn spanning_audio_clip_allows_strictly_in_range_fade_out_only() {
        let mut p = Project::default();
        let t = p.add_track("Audio").unwrap();
        let c = p.add_audio_clip(t, "Stem", "stem.wav", 0, 15_360).unwrap();
        let range = [7_680, 15_360];
        let mut edited = p.clone();
        edited.audio_clip_mut(t, c).unwrap().fade_out_ticks = 960;
        assert_eq!(outside(p.clone(), range), outside(edited.clone(), range));

        // Out-of-range fade-out (extends before bar 3) is still blocked.
        let mut bad = p.clone();
        bad.audio_clip_mut(t, c).unwrap().fade_out_ticks = 10_000;
        assert_ne!(outside(p, range), outside(bad, range));
    }

    #[test]
    fn audio_guard_ignores_post_song_tail_only_at_song_end() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, changed_frame: usize| {
            let path = dir.path().join(name);
            let mut w = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: RATE,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..10 {
                let s = i16::from(i == changed_frame);
                w.write_sample(s).unwrap();
                w.write_sample(s).unwrap();
            }
            w.finalize().unwrap();
            path
        };
        let a = write("a.wav", 99);
        let b = write("b.wav", 8); // changed past song end frame 6
        assert!(compare_audio_within(&a, &b, [2, 6], Some(6), &AtomicBool::new(false)).is_ok());
        assert!(compare_audio_within(&a, &b, [2, 6], None, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn blocked_audio_only_edit_never_offers_unrelated_midi_repair() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = Project::default();
        let mt = base.add_track("Keys").unwrap();
        let mc = base.add_clip(mt, "Verse", 0, 3_840).unwrap();
        base.add_note(mt, mc, 60, 90, 0, 480).unwrap();
        let at = base.add_track("Audio").unwrap();
        let ac = base.add_audio_clip(at, "Pad", "pad.wav", 0, 3_840).unwrap();
        let mut proposed = base.clone();
        proposed.audio_clip_mut(at, ac).unwrap().fade_out_ticks = 960;
        let mut projects = vec![base.clone(), proposed.clone()];
        let briefs = vec![critique::Brief {
            combination: false,
            focus: None,
            locked_parent: None,
            exact: false,
            letter: 'A',
            goals: Vec::new(),
            preserve: Default::default(),
            proposal: proposed,
        }];
        let verdicts = verify(
            &mut projects,
            &briefs,
            [0, 3_840],
            None,
            dir.path(),
            &AtomicBool::new(false),
            &|job, _| {
                let path = job.args["output_path"].as_str().unwrap();
                let mut w = hound::WavWriter::create(
                    path,
                    hound::WavSpec {
                        channels: 2,
                        sample_rate: RATE,
                        bits_per_sample: 16,
                        sample_format: hound::SampleFormat::Int,
                    },
                )
                .unwrap();
                w.write_sample(0i16).unwrap();
                w.write_sample(0i16).unwrap();
                w.finalize().unwrap();
                Ok(json!({"partial":false}))
            },
        )
        .unwrap();
        assert!(verdicts[1].blocked.is_some());
        assert!(
            verdicts[1].repair.is_none(),
            "must not synthesize an unrelated MIDI edit for an audio-only proposal"
        );
    }

    /// Verifies `proposal` against `base` with a fake renderer: note edits
    /// sound only inside `range`, fader moves sound everywhere.
    fn verify_one(base: &Project, proposal: Project, range: [u64; 2]) -> (Project, Verdict) {
        let dir = tempfile::tempdir().unwrap();
        let samples = range.map(|tick| base.tempo_map().tick_to_sample(tick, RATE));
        let mut projects = vec![base.clone(), proposal.clone()];
        let mut verdicts = verify(
            &mut projects,
            &[critique::Brief {
                focus: None,
                combination: false,
                locked_parent: None,
                exact: false,
                letter: 'A',
                goals: vec![],
                preserve: Default::default(),
                proposal,
            }],
            range,
            None,
            dir.path(),
            &AtomicBool::new(false),
            &|job, _| {
                let notes: u64 = job
                    .project
                    .tracks
                    .iter()
                    .flat_map(|t| &t.clips)
                    .flat_map(|c| &c.notes)
                    .map(|n| n.start_tick + n.duration_ticks + u64::from(n.velocity))
                    .sum();
                let mix: f32 = job.project.tracks.iter().map(|t| t.volume).sum();
                let mut w = hound::WavWriter::create(
                    job.args["output_path"].as_str().unwrap(),
                    hound::WavSpec {
                        channels: 2,
                        sample_rate: RATE,
                        bits_per_sample: 16,
                        sample_format: hound::SampleFormat::Int,
                    },
                )
                .unwrap();
                for frame in 0..samples[1] + 64 {
                    let inside = (samples[0]..samples[1]).contains(&frame);
                    let level = (mix * 1000.) as i16 + if inside { notes as i16 } else { 0 };
                    w.write_sample(level).unwrap();
                    w.write_sample(level).unwrap();
                }
                w.finalize().unwrap();
                Ok(json!({"partial":false}))
            },
        )
        .unwrap();
        (projects.remove(1), verdicts.remove(1))
    }

    #[test]
    fn blocked_mix_or_device_change_is_never_replaced_by_note_edits() {
        let mut base = Project::default();
        base.tracks.clear();
        let keys = base.add_track("Keys").unwrap();
        let clip = base.add_clip(keys, "Verse", 0, 7_680).unwrap();
        base.add_note(keys, clip, 60, 90, 3_840, 480).unwrap();
        let bass = base.add_track("Bass").unwrap();
        let mut fader = base.clone();
        fader.track_mut(bass).unwrap().volume = 0.3;
        let mut master = base.clone();
        master.master_volume = 0.4;
        let mut device = base.clone();
        device
            .track_mut(bass)
            .unwrap()
            .clap_effects
            .push(daw_core::ClapPluginConfig {
                plugin_id: "org.overdaw.compressor".into(),
                ..Default::default()
            });
        for proposal in [fader, master, device] {
            let (after, verdict) = verify_one(&base, proposal.clone(), [3_840, 7_680]);
            assert!(verdict.blocked.is_some());
            assert!(
                verdict.repair.is_none(),
                "a mix change must stay blocked, not turn into new notes"
            );
            assert_eq!(
                after, proposal,
                "the preview still holds what was asked for"
            );
        }
    }

    #[test]
    fn repair_never_varies_a_track_the_proposal_left_alone() {
        let mut base = Project::default();
        base.tracks.clear();
        let keys = base.add_track("Keys").unwrap();
        let verse = base.add_clip(keys, "Verse", 0, 7_680).unwrap();
        base.add_note(keys, verse, 60, 90, 3_840, 480).unwrap();
        let bass = base.add_track("Bass").unwrap();
        let line = base.add_clip(bass, "Line", 0, 7_680).unwrap();
        base.add_note(bass, line, 36, 90, 0, 480).unwrap();
        // Only the bass changes, and only outside the compared bars.
        let mut proposal = base.clone();
        proposal.clip_mut(bass, line).unwrap().notes[0].velocity = 40;
        let (after, _) = verify_one(&base, proposal, [3_840, 7_680]);
        assert_eq!(after.track(keys), base.track(keys));
    }
}
