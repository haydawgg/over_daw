//! How a version recognises audio takes: by their file and the place in it.

use super::*;

impl VersionClip for AudioClip {
    type Recording<'a> = &'a str;
    type Take = AudioTake;
    const LANES_HOLD_ALL: bool = false;

    fn on(track: &Track) -> &[Self] {
        &track.audio_clips
    }

    fn id(&self) -> u64 {
        self.id
    }

    fn set_id(&mut self, id: u64) {
        self.id = id;
    }

    fn start(&self) -> u64 {
        self.start_tick
    }

    fn length(&self) -> u64 {
        self.length_ticks
    }

    fn muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn has_choice(&self) -> bool {
        self.takes.len() > 1
    }

    fn cycle(&self) -> Option<u64> {
        self.looped.then(|| self.loop_cycle_ticks().max(1))
    }

    fn recordings(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.file_path.as_str())
            .chain(self.takes.iter().map(|t| t.file_path.as_str()))
    }

    /// Use exact offsets: copying a clip copies these values, whereas
    /// splitting a recording advances its offset.
    fn starts(&self) -> impl Iterator<Item = (&str, u64)> {
        std::iter::once((self.file_path.as_str(), self.offset_secs.to_bits())).chain(
            self.takes
                .iter()
                .map(|t| (t.file_path.as_str(), t.offset_secs.to_bits())),
        )
    }

    fn lanes(&self) -> Vec<AudioTake> {
        self.stored_takes()
    }

    fn move_to(&mut self, start: u64, tempo: &TempoMap) {
        self.retime(tempo, tempo, start);
    }

    /// How far `now` sits from where its recording was in `saved`, in ticks.
    fn moved_by(
        (saved, old_takes): &WithTakes<'_, Self>,
        (now, new_takes): &WithTakes<'_, Self>,
        tempo: &TempoMap,
    ) -> Option<i64> {
        let start = tempo.tick_to_seconds(saved.start_tick);
        let plain = !saved.follow_tempo && saved.warp_markers.is_empty();
        let expected = |slip: f64| -> i64 {
            // A cut of a repitched take starts further on in the file, or less
            // far, than the time before the cut.
            let slip = slip / saved.cut_rate(tempo);
            if !plain && (0.0..saved.source_duration_secs(tempo) - 1.0e-6).contains(&slip) {
                let offset = saved.tick_offset_at_source_secs(saved.offset_secs + slip, tempo);
                return saved.start_tick.saturating_add(offset) as i64;
            }
            // `now` starts earlier in the recording: count back at its own speed.
            let stretched = now.follow_tempo || !now.warp_markers.is_empty();
            if stretched && (0.0..now.source_duration_secs(tempo) - 1.0e-6).contains(&-slip) {
                let offset = now.tick_offset_at_source_secs(now.offset_secs - slip, tempo);
                return saved.start_tick as i64 - offset as i64;
            }
            let at = start + slip;
            if at < 0.0 {
                -(tempo.seconds_to_tick(-at) as i64)
            } else {
                tempo.seconds_to_tick(at) as i64
            }
        };
        // Where both clips play the same part of a recording at the same moment,
        // nothing moved, however either was cut, pitched or stretched.
        let both = saved.start_tick.max(now.start_tick);
        let cuts = (both < saved.end_tick().min(now.end_tick()))
            .then(|| cut_at(saved, both, tempo).zip(cut_at(now, both, tempo)))
            .flatten();
        let in_place = |old: &AudioTake, new: &AudioTake| {
            let place = |clip: &AudioClip, take: &AudioTake, (own, other): (f64, f64)| {
                let own_file = take.file_path == clip.file_path;
                take.offset_secs + if own_file { own } else { other }
            };
            cuts.is_some_and(|(before, after)| {
                (place(saved, old, before) - place(now, new, after)).abs() < SAME_PLACE_SECS
            })
        };
        let mut candidates = Vec::new();
        for old in old_takes {
            for new in new_takes {
                if old.file_path != new.file_path {
                    continue;
                }
                if in_place(old, new) {
                    candidates.push(0);
                } else {
                    candidates
                        .push(now.start_tick as i64 - expected(new.offset_secs - old.offset_secs));
                }
            }
        }
        // Passes of one loop recording match each other a cycle apart too. The
        // true distance is the one most of them agree on.
        let votes = |shift: i64| {
            candidates
                .iter()
                .filter(|c| (**c - shift).abs() < BEAT / 4)
                .count()
        };
        let mut shift = candidates
            .iter()
            .copied()
            .max_by_key(|&c| (votes(c), std::cmp::Reverse(c.abs())))?;
        if saved.looped && overlaps(*saved, *now) {
            // Any later repetition of a loop is the same place.
            let cycle = saved.loop_cycle_ticks().max(1) as i64;
            let phase = shift.rem_euclid(cycle);
            if phase <= 1 || cycle - phase <= 1 {
                shift = 0;
            }
        }
        Some(if shift.abs() <= 2 { 0 } else { shift })
    }

    /// A version's clip offering every take the clips under it have now. It is
    /// cut only where a shorter recording was added.
    fn with_newer_takes(
        clip: &Self,
        now: &[&Self],
        tempo: &TempoMap,
        allocate: &mut impl FnMut() -> u64,
    ) -> Vec<Self> {
        let under: Vec<&AudioClip> = now
            .iter()
            .copied()
            .filter(|c| overlaps(*c, clip) && shares_recording(*c, clip))
            .collect();
        let finder = TakeFinder::new(under.iter().copied().chain([clip]));
        // Whether `take`, cut to start at `at`, reaches the whole clip.
        let everywhere = |take: &AudioTake, at: u64| {
            let lead = cut_at(clip, at, tempo).map_or(0.0, |(own, other)| {
                if take.file_path == clip.file_path {
                    own
                } else {
                    other
                }
            });
            finder.find(&takes_at(clip, at, tempo), take).is_some()
                || take.offset_secs - lead > -SAME_PLACE_SECS
                    && under
                        .iter()
                        .all(|c| finder.find(&takes_at(c, at, tempo), take).is_some())
        };
        let mut pieces = vec![clip.clone()];
        if !clip.looped && clip.warp_markers.is_empty() {
            for other in &under {
                let at = clip.start_tick.max(other.start_tick);
                if takes_at(other, at, tempo).iter().all(|t| everywhere(t, at)) {
                    continue;
                }
                for cut in [other.start_tick, other.end_tick()] {
                    if let Some(index) = pieces
                        .iter()
                        .position(|p| p.start_tick < cut && cut < p.end_tick())
                    {
                        let cut_up = Project::split_audio_at(allocate, &pieces[index], cut, tempo);
                        pieces.splice(index..index + 1, cut_up);
                    }
                }
            }
        }
        for piece in &mut pieces {
            let at = piece.start_tick;
            let mine = piece.stored_takes();
            let mut order: Vec<&AudioClip> = under
                .iter()
                .copied()
                .filter(|c| overlaps(*c, piece))
                .collect();
            order.sort_by_key(|c| std::cmp::Reverse(overlap_ticks(*c, piece)));
            let mut takes: Vec<AudioTake> = Vec::new();
            for other in order {
                let whole = other.start_tick <= at && piece.end_tick() <= other.end_tick();
                for take in takes_at(other, at, tempo) {
                    if finder.find(&takes, &take).is_none() && (whole || everywhere(&take, at)) {
                        takes.push(take);
                    }
                }
            }
            for take in &mine {
                match finder.find(&takes, take) {
                    // The version's own slip wins over a later one.
                    Some(index) => {
                        takes[index].offset_secs = take.offset_secs;
                        takes[index].name.clone_from(&take.name);
                    }
                    None => takes.push(take.clone()),
                }
            }
            let active = &mine[piece.active_take.min(mine.len() - 1)];
            piece.active_take = finder.find(&takes, active).unwrap_or(0);
            piece.takes = if takes.len() > 1 || !clip.takes.is_empty() {
                takes
            } else {
                Vec::new()
            };
            if piece.takes.is_empty() {
                piece.active_take = 0;
            }
        }
        pieces
    }
}

/// Finds one take in another list. Loop recording puts every pass in one
/// file, so there the place in the file tells them apart. A pass alone in its
/// file is the same take however far it was slipped.
struct TakeFinder(HashSet<String>);

impl TakeFinder {
    fn new<'a>(clips: impl IntoIterator<Item = &'a AudioClip>) -> Self {
        let mut shared = HashSet::new();
        for clip in clips {
            for (index, take) in clip.takes.iter().enumerate() {
                if clip.takes[..index]
                    .iter()
                    .any(|t| t.file_path == take.file_path)
                {
                    shared.insert(take.file_path.clone());
                }
            }
        }
        Self(shared)
    }

    /// Where in `takes` the take `take` is, both cut to the same start.
    fn find(&self, takes: &[AudioTake], take: &AudioTake) -> Option<usize> {
        let gap = |t: &AudioTake| (t.offset_secs - take.offset_secs).abs();
        let (index, nearest) = takes
            .iter()
            .enumerate()
            .filter(|(_, t)| t.file_path == take.file_path)
            .min_by(|a, b| gap(a.1).total_cmp(&gap(b.1)))?;
        (gap(nearest) < SAME_TAKE_SECS || !self.0.contains(&take.file_path)).then_some(index)
    }
}

/// One stretch of sound, with splits that change nothing joined up.
#[derive(Debug, Clone)]
struct Heard {
    clip: AudioClip,
    /// Source position at the end.
    source_end: f64,
    /// Whole fades in song ticks: anchor and length, `(0, 0)` for none.
    fade_in: (i64, u64),
    fade_out: (i64, u64),
}

impl Heard {
    fn new(clip: &AudioClip, tempo: &TempoMap) -> Self {
        let (start, end) = (clip.start_tick as i64, clip.end_tick() as i64);
        let fade = |ticks: u64, hidden: u64, anchor: i64| {
            if ticks > hidden {
                (anchor, ticks)
            } else {
                (0, 0)
            }
        };
        let mut plain = clip.clone();
        // Not heard: identity, labels and the takes that are not playing.
        plain.id = 0;
        plain.name.clear();
        plain.takes.clear();
        plain.active_take = 0;
        plain.color = None;
        plain.recording_gaps.clear();
        plain.recording_errors = 0;
        plain.unwarped_take_window = None;
        Self {
            source_end: clip.offset_secs
                + (tempo.tick_to_seconds(clip.end_tick()) - tempo.tick_to_seconds(clip.start_tick))
                    * clip.cut_rate(tempo),
            fade_in: fade(
                clip.fade_in_ticks,
                clip.fade_in_offset_ticks,
                start - clip.fade_in_offset_ticks as i64,
            ),
            fade_out: fade(
                clip.fade_out_ticks,
                clip.fade_out_offset_ticks,
                end + clip.fade_out_offset_ticks as i64,
            ),
            clip: plain,
        }
    }

    fn is_plain(&self) -> bool {
        !self.clip.looped && !self.clip.follow_tempo && self.clip.warp_markers.is_empty()
    }

    fn same_settings(&self, other: &Self) -> bool {
        let (a, b) = (&self.clip, &other.clip);
        a.file_path == b.file_path
            && (a.gain - b.gain).abs() < 1.0e-6
            && a.pitch_semitones == b.pitch_semitones
            && a.detune_cents.to_bits() == b.detune_cents.to_bits()
            && a.stretch_mode == b.stretch_mode
    }

    /// Adds `next` when nothing audible separates the two.
    fn join(&mut self, next: &Self) -> bool {
        let none = |fade: (i64, u64)| fade.1 == 0;
        let joins = self.is_plain()
            && next.is_plain()
            && self.same_settings(next)
            && self.clip.end_tick() == next.clip.start_tick
            && (self.source_end - next.clip.offset_secs).abs() < 1.0e-5
            && (none(self.fade_out) || self.fade_out == next.fade_out)
            && (none(next.fade_in) || self.fade_in == next.fade_in);
        if joins {
            self.clip.length_ticks += next.clip.length_ticks;
            self.source_end = next.source_end;
            self.fade_out = next.fade_out;
        }
        joins
    }

    fn sounds_like(&self, other: &Self) -> bool {
        let (a, b) = (&self.clip, &other.clip);
        self.same_settings(other)
            && (a.start_tick, a.length_ticks) == (b.start_tick, b.length_ticks)
            && (a.offset_secs - b.offset_secs).abs() < 1.0e-5
            && self.fade_in == other.fade_in
            && self.fade_out == other.fade_out
            && (self.fade_in.1 == 0 || a.fade_in_curve == b.fade_in_curve)
            && (self.fade_out.1 == 0 || a.fade_out_curve == b.fade_out_curve)
            && (self.is_plain() && other.is_plain()
                || (a.looped, a.follow_tempo, a.loop_length_ticks)
                    == (b.looped, b.follow_tempo, b.loop_length_ticks)
                    && a.source_window_secs == b.source_window_secs
                    && a.warp_markers == b.warp_markers)
    }
}

fn heard(clips: &[AudioClip], tempo: &TempoMap) -> Vec<Heard> {
    let mut all: Vec<Heard> = clips
        .iter()
        .filter(|c| !c.muted)
        .map(|c| Heard::new(c, tempo))
        .collect();
    let in_order = |a: &Heard, b: &Heard| {
        (a.clip.start_tick, a.clip.length_ticks, &a.clip.file_path)
            .cmp(&(b.clip.start_tick, b.clip.length_ticks, &b.clip.file_path))
            .then(a.clip.offset_secs.total_cmp(&b.clip.offset_secs))
    };
    all.sort_by(in_order);
    let mut out: Vec<Heard> = Vec::with_capacity(all.len());
    for next in all {
        if !out.iter_mut().rev().take(8).any(|h| h.join(&next)) {
            out.push(next);
        }
    }
    out.sort_by(in_order);
    out
}

pub(super) fn same_sound(a: &[AudioClip], b: &[AudioClip], tempo: &TempoMap) -> bool {
    let (a, b) = (heard(a, tempo), heard(b, tempo));
    a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| a.sounds_like(b))
}
