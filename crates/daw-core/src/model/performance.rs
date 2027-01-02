//! Bars and beats that follow a recording.
//!
//! A performance played without a click has beats at known moments. This
//! module builds the tempo map that puts the song's beats on those moments,
//! and decides what every other part does when the map changes:
//!
//! - Recordings keep their sound and their timing against each other. When
//!   the first downbeat needs room to reach a bar line, all of them move
//!   later together. Nothing is trimmed or stretched.
//! - Parts written on bars and beats stay there: step patterns, loops,
//!   audio set to follow the tempo, the loop and punch ranges, and the MIDI
//!   and markers too unless they are to stay with the recording.

use super::*;
use std::collections::HashSet;

/// What happens to parts that were played or placed by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OtherParts {
    /// They keep their bars and beats, and so follow the new tempo.
    #[default]
    OnBars,
    /// They keep their moments against the recording, for MIDI that was
    /// played along with it.
    WithRecording,
}

/// Where the beats of a performance are, and where they should go.
#[derive(Debug, Clone, PartialEq)]
pub struct Performance {
    /// Moments of the beats in the song as it is now, in seconds.
    pub beats: Vec<f64>,
    /// Index of a beat that starts a bar.
    pub downbeat: usize,
    /// The bar that beat should start, counted from zero. `None` picks the
    /// nearest one with room for what comes before.
    pub bar: Option<u64>,
    /// How far a beat may stay from its place on the grid, in seconds. Zero
    /// changes the tempo at every beat.
    pub slack: f64,
    /// Beats placed by hand, which the grid must meet exactly.
    pub exact: Vec<usize>,
    pub others: OtherParts,
}

/// A tempo map for a [`Performance`], ready to look at before it is applied.
#[derive(Debug, Clone, PartialEq)]
pub struct TempoPlan {
    pub bpm: f64,
    pub points: Vec<TempoPoint>,
    /// Where each beat lands on the grid.
    pub ticks: Vec<u64>,
    /// The bar the chosen downbeat starts, counted from zero.
    pub bar: u64,
    /// How much later the recordings play.
    pub shift_secs: f64,
    /// Quarter notes a minute, over the performance.
    pub slowest: f64,
    pub fastest: f64,
    pub average: f64,
    /// The furthest any beat is from the grid, in seconds.
    pub worst_secs: f64,
    /// The tempo of the bar that leads in, when music before it stays.
    pub approach: Option<f64>,
    pub others: OtherParts,
}

/// Shifts are whole samples at every common rate (44.1, 48 kHz and their
/// multiples), so that a moved recording plays the very same samples.
const SHIFT_STEPS: f64 = 300.0;
/// A first beat this close to the start counts as being on it.
const ON_START: f64 = 0.012;

/// Ticks from one felt beat to the next: a dotted quarter in 6/8.
#[must_use]
pub fn felt_beat_ticks(meter: TimeSignature) -> u64 {
    if beat_in_thirds(meter) {
        meter.ticks_per_beat() * 3
    } else {
        meter.ticks_per_beat()
    }
}

/// Whether a felt beat divides into three, as in 6/8.
#[must_use]
pub fn beat_in_thirds(meter: TimeSignature) -> bool {
    meter.denominator >= 8 && meter.numerator.is_multiple_of(3)
}

/// Felt beats in a bar.
#[must_use]
pub fn felt_beats_per_bar(meter: TimeSignature) -> u64 {
    (meter.ticks_per_bar() / felt_beat_ticks(meter)).max(1)
}

impl Project {
    /// Works out the tempo map that puts the grid on a performance.
    /// `start_secs` is where its recording starts in the song.
    ///
    /// # Errors
    /// The reason, for the user, when the beats can't be a tempo or the bar
    /// can't be reached.
    pub fn plan_tempo(
        &self,
        performance: &Performance,
        start_secs: f64,
    ) -> Result<TempoPlan, &'static str> {
        let beats = &performance.beats;
        if beats.len() < 2 || beats.len() > 50_000 {
            return Err("Two beats or more are needed to set a tempo.");
        }
        if performance.downbeat >= beats.len()
            || !beats.iter().all(|b| b.is_finite() && *b >= 0.0)
            || beats.windows(2).any(|b| b[1] - b[0] < 0.02)
        {
            return Err("The beats are out of order. Find them again.");
        }
        let old = self.tempo_map();
        let meter = self.signature_map();
        let on_bars = self.parts_on_bars(performance.others);
        let early = self.music_before(old.seconds_to_tick(start_secs), &on_bars);
        let earliest = self.earliest_moving_secs(&on_bars, &old);
        let downbeat_tick = old.seconds_to_tick(beats[performance.downbeat]);
        let near = {
            let bar = meter.bar_index(downbeat_tick);
            let (from, to) = (meter.bar_tick(bar), meter.bar_tick(bar + 1));
            if downbeat_tick - from <= to - downbeat_tick {
                bar
            } else {
                bar + 1
            }
        };
        let place = |bar: u64| -> Result<TempoPlan, &'static str> {
            let ticks = beat_ticks(
                &meter,
                meter.bar_tick(bar),
                beats.len(),
                performance.downbeat,
            )
            .ok_or("Not enough room before the first beat. Choose a later bar.")?;
            if early {
                self.plan_after_music(performance, &ticks, bar, &old, &meter)
            } else {
                self.plan_from_the_top(performance, &ticks, bar, earliest)
            }
        };
        match performance.bar {
            Some(bar) => place(bar),
            None if early => {
                // The bar whose lead-in changes speed the least.
                (near.saturating_sub(2)..=near + 2)
                    .filter_map(|bar| place(bar).ok())
                    .min_by(|a, b| {
                        let strain = |p: &TempoPlan| {
                            let before = old.bpm_at_tick(meter.bar_tick(p.bar).saturating_sub(1));
                            p.approach.map_or(9.0, |bpm| (bpm / before).ln().abs())
                        };
                        strain(a).total_cmp(&strain(b))
                    })
                    .map_or_else(|| place(near), Ok)
            }
            None => (near..near + 3)
                .find_map(|bar| place(bar).ok())
                .map_or_else(|| place(near), Ok),
        }
    }

    /// The song starts with the performance: whole bars at its opening tempo
    /// lead in, and the recordings move later to meet them.
    fn plan_from_the_top(
        &self,
        performance: &Performance,
        ticks: &[u64],
        bar: u64,
        earliest: f64,
    ) -> Result<TempoPlan, &'static str> {
        let beats = &performance.beats;
        let opening = opening_bpm(beats, ticks);
        let (first_tick, first) = (ticks[0], beats[0]);
        let lead = tick_secs(first_tick, opening);
        let shift = ((lead - first) * SHIFT_STEPS).round() / SHIFT_STEPS;
        let (shift, bpm, first) = if first_tick == 0 {
            if first - earliest > ON_START {
                return Err("The recording starts before that bar. Choose a later bar.");
            }
            // The first beat is the start: only what is ahead of it moves.
            let shift = if earliest > 0.0 {
                -(earliest * SHIFT_STEPS).floor() / SHIFT_STEPS
            } else {
                0.0
            };
            (shift, None, -shift)
        } else {
            if earliest + shift < -1e-9 {
                return Err("The recording starts before that bar. Choose a later bar.");
            }
            let bpm = first_tick as f64 * 60.0 / (f64::from(PPQ) * (first + shift));
            (shift, Some(bpm), first)
        };
        let mut moments: Vec<f64> = beats.iter().map(|b| b + shift).collect();
        moments[0] = first + shift;
        let mut plan = fit(performance, ticks, &moments)?;
        let start = std::mem::take(&mut plan.points);
        let mut points = start.into_iter();
        match bpm {
            Some(bpm) => {
                check_bpm(bpm)?;
                plan.bpm = bpm;
                plan.points = points.collect();
            }
            None => {
                plan.bpm = points.next().map_or(plan.average, |p| p.bpm);
                plan.points = points.collect();
            }
        }
        plan.bar = bar;
        plan.shift_secs = shift;
        self.keep_later_tempo(&mut plan, ticks, performance.others);
        Ok(plan)
    }

    /// Music on bars comes first: it keeps its tempo, and the last bar before
    /// the performance gives or takes the difference. Nothing moves in time.
    fn plan_after_music(
        &self,
        performance: &Performance,
        ticks: &[u64],
        bar: u64,
        old: &TempoMap,
        meter: &crate::SignatureMap,
    ) -> Result<TempoPlan, &'static str> {
        const TOO_FAR: &str = "That bar is too far from where you played. Choose a nearer one, or move the recording.";
        let first_tick = ticks[0];
        let from = meter.bar_tick(meter.bar_index(first_tick.saturating_sub(1)));
        let room = performance.beats[0] - old.tick_to_seconds(from);
        if first_tick <= from || room <= 0.0 {
            return Err(TOO_FAR);
        }
        let approach = (first_tick - from) as f64 * 60.0 / (f64::from(PPQ) * room);
        let before = old.bpm_at_tick(from);
        if !(0.6..=1.67).contains(&(approach / before)) || check_bpm(approach).is_err() {
            return Err(TOO_FAR);
        }
        let mut plan = fit(performance, ticks, &performance.beats)?;
        plan.bpm = self.transport.bpm;
        let mut points: Vec<TempoPoint> = self
            .tempo_points
            .iter()
            .copied()
            .filter(|p| p.tick < from)
            .collect();
        if from == 0 {
            plan.bpm = approach;
        } else {
            points.push(TempoPoint {
                tick: from,
                bpm: approach,
            });
        }
        points.append(&mut plan.points);
        plan.points = points;
        plan.bar = bar;
        plan.approach = Some(approach);
        self.keep_later_tempo(&mut plan, ticks, performance.others);
        Ok(plan)
    }

    /// Tempo changes written on bars after the performance stay.
    fn keep_later_tempo(&self, plan: &mut TempoPlan, ticks: &[u64], others: OtherParts) {
        let end = ticks[ticks.len() - 1];
        if others == OtherParts::OnBars {
            let later = self.tempo_points.iter().filter(|p| p.tick > end).copied();
            plan.points.extend(later);
        }
        normalize_tempo_points(&mut plan.points);
    }

    /// Whether music that keeps its bars starts before `tick`.
    fn music_before(&self, tick: u64, on_bars: &HashSet<u64>) -> bool {
        let bar = self.signature_map().floor(tick, GridDivision::Bar);
        // Even when hand-played MIDI follows the recording, loops, linked
        // phrases, step/chord parts and Follow Tempo audio stay on bars.
        self.tracks.iter().any(|track| {
            track.clips.iter().any(|c| {
                c.start_tick < bar
                    && on_bars.contains(&c.id)
                    && (!c.notes.is_empty() || !c.control_events.is_empty())
            }) || track
                .audio_clips
                .iter()
                .any(|c| c.follow_tempo && c.start_tick < bar)
        })
    }

    /// Where the first part that keeps its moment starts.
    fn earliest_moving_secs(&self, fixed: &HashSet<u64>, tempo: &TempoMap) -> f64 {
        self.tracks
            .iter()
            .flat_map(|track| {
                let audio = track
                    .audio_clips
                    .iter()
                    .filter(|c| !c.follow_tempo)
                    .map(|c| c.start_tick);
                let midi = track
                    .clips
                    .iter()
                    .filter(|c| !fixed.contains(&c.id))
                    .map(|c| c.start_tick);
                audio.chain(midi)
            })
            .min()
            .map_or(0.0, |tick| tempo.tick_to_seconds(tick))
    }

    /// MIDI clips that stay on their bars. Steps and loops are made of bars,
    /// and so are linked phrases and parts written from a chord lane.
    fn parts_on_bars(&self, others: OtherParts) -> HashSet<u64> {
        let written: HashSet<u64> = self
            .song_lab
            .harmony
            .iter()
            .flat_map(|h| h.parts.iter().flat_map(|(_, clips)| *clips))
            .collect();
        self.tracks
            .iter()
            .flat_map(|track| &track.clips)
            .filter(|clip| {
                others == OtherParts::OnBars
                    || clip.pattern.is_some()
                    || clip.looped
                    || written.contains(&clip.id)
                    || self.phrase_of(clip.id).is_some()
            })
            .map(|clip| clip.id)
            .collect()
    }

    /// Whether some MIDI can go either way, and whether some always stays on
    /// its bars.
    #[must_use]
    pub fn midi_choices(&self) -> (bool, bool) {
        let fixed = self.parts_on_bars(OtherParts::WithRecording);
        let mut clips = self.tracks.iter().flat_map(|t| &t.clips);
        (
            clips
                .clone()
                .any(|c| !c.notes.is_empty() && !fixed.contains(&c.id)),
            clips.any(|c| fixed.contains(&c.id)),
        )
    }

    /// Saved take choices know their clips by where they start and end.
    fn move_saved_takes(&self, song: &mut Self) {
        for comp in &mut song.song_lab.comps {
            let (Some(old), Some(new)) = (
                self.track(comp.track),
                song.tracks.iter().find(|t| t.id == comp.track),
            ) else {
                continue;
            };
            let pairs = || old.audio_clips.iter().zip(&new.audio_clips);
            for choice in &mut comp.choices {
                if let Some((_, clip)) = pairs().find(|(c, _)| c.start_tick == choice.start) {
                    choice.start = clip.start_tick;
                }
                if let Some((_, clip)) = pairs().find(|(c, _)| c.end_tick() == choice.end) {
                    choice.end = clip.end_tick();
                }
            }
        }
    }

    /// Whether the MIDI in the song looks played along by hand rather than
    /// written on the grid.
    #[must_use]
    pub fn midi_was_played_freely(&self) -> bool {
        let (mut free, mut all) = (0_usize, 0_usize);
        for clip in self.tracks.iter().flat_map(|t| &t.clips) {
            if clip.pattern.is_some() || clip.looped {
                continue;
            }
            for note in &clip.notes {
                // Sixteenths and eighth triplets, give or take a swing.
                let tick = clip.start_tick.saturating_add(note.start_tick);
                let off = [240_u64, 320]
                    .map(|step| (tick % step).min(step - tick % step))
                    .into_iter()
                    .min();
                all += 1;
                free += usize::from(off > Some(12));
            }
        }
        all > 0 && free * 2 > all
    }

    /// Sets the tempo of a plan made for this project and moves its parts.
    ///
    /// # Errors
    /// The reason, for the user. The project is unchanged.
    pub fn apply_tempo_plan(&mut self, plan: &TempoPlan) -> Result<(), &'static str> {
        let old = self.tempo_map();
        let mut song = self.clone();
        song.transport.bpm = crate::time::clamp_bpm(plan.bpm);
        song.tempo_points.clone_from(&plan.points);
        let new = song.tempo_map();
        let time = Moments {
            old: &old,
            new: &new,
            shift: plan.shift_secs,
        };
        let on_bars = self.parts_on_bars(plan.others);
        // Parts without clips, like buses, go with the rest of the song.
        let written = song.tracks.iter().any(|t| {
            t.clips.iter().any(|c| on_bars.contains(&c.id))
                || t.audio_clips.iter().any(|c| c.follow_tempo)
        });
        for track in &mut song.tracks {
            let recorded = track.audio_clips.iter().any(|c| !c.follow_tempo);
            let moved = recorded
                || track.clips.iter().any(|c| !on_bars.contains(&c.id))
                || (track.clips.is_empty() && track.audio_clips.is_empty() && !written);
            let stays = track.clips.iter().any(|c| on_bars.contains(&c.id))
                || track.audio_clips.iter().any(|c| c.follow_tempo);
            if track.is_frozen() && stays {
                return Err(
                    "Unfreeze the tracks that play on bars first, so they can follow the new tempo.",
                );
            }
            if !moved {
                continue;
            }
            let track = &mut **track;
            if let Some(frozen) = &mut track.frozen {
                // Everything in it keeps its moment, so the render does too.
                frozen.follow_tempo = false;
            }
            for clip in track.audio_clips.iter_mut().chain(&mut track.frozen) {
                time.move_audio(clip);
            }
            for clip in track.version_clips_mut() {
                time.move_audio(clip);
            }
            // A version stays where the part it is a version of is.
            let stay: Vec<(u64, bool)> = track
                .clips
                .iter()
                .flat_map(|c| {
                    let takes = 0..c.takes.len().max(1);
                    let stays = on_bars.contains(&c.id);
                    takes.map(move |i| (c.source(i).id, stays))
                })
                .collect();
            let phrases: HashSet<u64> = track
                .take_versions
                .saved
                .iter()
                .flat_map(|v| v.phrases.iter().flat_map(|p| &p.clips))
                .copied()
                .collect();
            track.change_version_midi(|mut clips| {
                for clip in &mut clips {
                    let now = (0..clip.takes.len().max(1)).find_map(|i| {
                        let id = clip.source(i).id;
                        stay.iter().find(|(other, _)| *other == id && id != 0)
                    });
                    let stays = now.map_or_else(
                        || {
                            plan.others == OtherParts::OnBars
                                || clip.looped
                                || phrases.contains(&clip.id)
                        },
                        |(_, stays)| *stays,
                    );
                    if !stays {
                        time.move_midi(clip);
                    }
                }
                clips
            });
            for clip in &mut track.clips {
                if !on_bars.contains(&clip.id) {
                    time.move_midi(clip);
                }
            }
            time.move_lane(&mut track.volume_automation);
            time.move_lane(&mut track.pan_automation);
            for send in &mut track.send_automation {
                time.move_lane(&mut send.lane);
            }
            for param in &mut track.param_automation {
                time.move_lane(&mut param.lane);
            }
        }
        if !written {
            time.move_lane(&mut song.master_volume_automation);
            for param in &mut song.master_param_automation {
                time.move_lane(&mut param.lane);
            }
            let meter = song.signature_map();
            for marker in &mut song.markers {
                let tick = time.tick(marker.tick);
                // Someone marking a moment means the beat it is on.
                let beat = meter.snap(tick, GridDivision::Beat);
                marker.tick = if beat.abs_diff(tick) <= u64::from(PPQ) / 4 {
                    beat
                } else {
                    tick
                };
            }
            song.markers.sort_by_key(|m| m.tick);
        }
        for track in self.tracks.iter().filter(|t| t.edit_group != 0) {
            for clip in &track.audio_clips {
                if self.linked_audio_members(track.id, clip.id)
                    != song.linked_audio_members(track.id, clip.id)
                {
                    return Err(
                        "This would pull linked microphones apart. Unlink the tracks, or give their clips the same Follow Tempo setting.",
                    );
                }
            }
        }
        self.move_saved_takes(&mut song);
        *self = song;
        Ok(())
    }
}

/// The tick of every beat, counted both ways from the downbeat. `None` when
/// a beat would fall before the song.
fn beat_ticks(
    meter: &crate::SignatureMap,
    downbeat_tick: u64,
    count: usize,
    downbeat: usize,
) -> Option<Vec<u64>> {
    let mut ticks = vec![downbeat_tick; count];
    for i in (0..downbeat).rev() {
        // An imported meter change can end the preceding bar partway
        // through a felt beat. Count from that bar's start, not from its end.
        let before = ticks[i + 1].checked_sub(1)?;
        let bar_start = meter.bar_tick(meter.bar_index(before));
        let beat = felt_beat_ticks(meter.at(before));
        ticks[i] = bar_start + (before - bar_start) / beat * beat;
    }
    for i in downbeat + 1..count {
        let last = ticks[i - 1];
        let bar_end = meter.bar_tick(meter.bar_index(last).saturating_add(1));
        ticks[i] = last
            .saturating_add(felt_beat_ticks(meter.at(last)))
            .min(bar_end);
    }
    Some(ticks)
}

fn tick_secs(ticks: u64, bpm: f64) -> f64 {
    ticks as f64 * 60.0 / (bpm * f64::from(PPQ))
}

/// The typical tempo of the first few beats.
fn opening_bpm(beats: &[f64], ticks: &[u64]) -> f64 {
    let last = (beats.len() - 1).min(4);
    let bpm = (ticks[last] - ticks[0]) as f64 * 60.0 / (f64::from(PPQ) * (beats[last] - beats[0]));
    crate::time::clamp_bpm(bpm)
}

fn check_bpm(bpm: f64) -> Result<(), &'static str> {
    if bpm < crate::time::MIN_BPM {
        Err("Two beats are too far apart to be a tempo. Add beats between them.")
    } else if bpm > crate::time::MAX_BPM {
        Err("The beats are too close together to be a tempo. Try half speed.")
    } else {
        Ok(())
    }
}

/// Tempo changes that put `moments` on `ticks` within the performance's
/// slack, with as few changes as that takes. The first is at the first beat.
fn fit(
    performance: &Performance,
    ticks: &[u64],
    moments: &[f64],
) -> Result<TempoPlan, &'static str> {
    let n = ticks.len();
    let exact: HashSet<usize> = performance.exact.iter().copied().collect();
    // best[j]: fewest changes to reach beat `j`, then the smallest error.
    let mut best = vec![(0_usize, 0.0_f64, 0_usize); n];
    for slot in best.iter_mut().skip(1) {
        *slot = (usize::MAX, f64::INFINITY, 0);
    }
    for i in 0..n - 1 {
        let (mut low, mut high) = (0.0_f64, f64::INFINITY);
        let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
        let (count, error, _) = best[i];
        for j in i + 1..n {
            let (x, y) = ((ticks[j] - ticks[i]) as f64, moments[j] - moments[i]);
            let slope = y / x;
            // Beats passed on the way narrow the lines that serve them all.
            if j == i + 1 || (slope >= low && slope <= high) {
                let off = (yy - 2.0 * slope * xy + slope * slope * xx).max(0.0);
                let candidate = (count + 1, error + off, i);
                if (candidate.0, candidate.1) < (best[j].0, best[j].1) {
                    best[j] = candidate;
                }
            }
            if exact.contains(&j) {
                break;
            }
            low = low.max((y - performance.slack) / x);
            high = high.min((y + performance.slack) / x);
            if low > high {
                break;
            }
            xx += x * x;
            xy += x * y;
            yy += y * y;
        }
    }
    let mut stops = vec![n - 1];
    while let Some(&j) = stops.last()
        && j > 0
    {
        stops.push(best[j].2);
    }
    stops.reverse();
    let mut points = Vec::with_capacity(stops.len());
    let mut worst = 0.0_f64;
    for pair in stops.windows(2) {
        let (i, j) = (pair[0], pair[1]);
        let secs = (moments[j] - moments[i]) / (ticks[j] - ticks[i]) as f64;
        let bpm = 60.0 / (secs * f64::from(PPQ));
        check_bpm(bpm)?;
        points.push(TempoPoint {
            tick: ticks[i],
            bpm,
        });
        for k in i..j {
            let on_grid = moments[i] + (ticks[k] - ticks[i]) as f64 * secs;
            worst = worst.max((on_grid - moments[k]).abs());
        }
    }
    let quarters = (ticks[n - 1] - ticks[0]) as f64 / f64::from(PPQ);
    let speeds: Vec<f64> = if performance.slack > 0.0 {
        points.iter().map(|p| p.bpm).collect()
    } else {
        // Over a few beats at a time: one early note isn't a tempo.
        let span = 4.min(n - 1);
        (0..n - span)
            .map(|i| {
                (ticks[i + span] - ticks[i]) as f64 * 60.0
                    / (f64::from(PPQ) * (moments[i + span] - moments[i]))
            })
            .collect()
    };
    Ok(TempoPlan {
        bpm: points[0].bpm,
        points,
        ticks: ticks.to_vec(),
        bar: 0,
        shift_secs: 0.0,
        slowest: speeds.iter().copied().fold(f64::INFINITY, f64::min),
        fastest: speeds.iter().copied().fold(0.0, f64::max),
        average: quarters * 60.0 / (moments[n - 1] - moments[0]),
        worst_secs: worst,
        approach: None,
        others: performance.others,
    })
}

/// Carries moments of the song from one tempo map to another.
struct Moments<'a> {
    old: &'a TempoMap,
    new: &'a TempoMap,
    shift: f64,
}

impl Moments<'_> {
    fn secs(&self, tick: u64) -> f64 {
        self.old.tick_to_seconds(tick) + self.shift
    }

    fn tick(&self, tick: u64) -> u64 {
        self.new.seconds_to_tick(self.secs(tick))
    }

    /// Like [`Self::tick`], for events trimmed off the front of a clip that
    /// may lie before the song.
    fn tick_before(&self, tick: i64) -> i64 {
        if let Ok(tick) = u64::try_from(tick) {
            let secs = self.secs(tick);
            if secs >= 0.0 {
                return i64::try_from(self.new.seconds_to_tick(secs)).unwrap_or(i64::MAX);
            }
            return (secs * self.new.base_bpm() * f64::from(PPQ) / 60.0).round() as i64;
        }
        let secs = tick as f64 * 60.0 / (self.old.base_bpm() * f64::from(PPQ)) + self.shift;
        if secs >= 0.0 {
            i64::try_from(self.new.seconds_to_tick(secs)).unwrap_or(i64::MAX)
        } else {
            (secs * self.new.base_bpm() * f64::from(PPQ) / 60.0).round() as i64
        }
    }

    fn move_audio(&self, clip: &mut AudioClip) {
        if clip.follow_tempo {
            return;
        }
        if clip.looped || !clip.warp_markers.is_empty() {
            let start = self.tick(clip.start_tick);
            clip.retime(self.old, self.new, start);
            return;
        }
        let rate = clip.direct_playback_rate(
            self.old,
            clip.start_tick,
            clip.end_tick(),
            clip.length_ticks.max(1),
        );
        // Ticks are coarser than samples. The rest of the way is made up in
        // the file, so that the sound itself doesn't move at all.
        let secs = self.secs(clip.start_tick);
        let mut start = self.new.seconds_to_tick(secs);
        let mut rest = self.new.tick_to_seconds(start) - secs;
        let room = clip
            .takes
            .iter()
            .map(|t| t.offset_secs)
            .chain([clip.offset_secs])
            .fold(f64::INFINITY, f64::min);
        if rest < -1e-9 && room + rest * rate < 0.0 {
            start += 1;
            rest = self.new.tick_to_seconds(start) - secs;
        }
        let (old_start, old_end) = (clip.start_tick, clip.end_tick());
        let end = self.tick(old_end).max(start + 1);
        let span = |from: u64, to: u64| self.tick(to).saturating_sub(self.tick(from));
        // Each fade from its anchor, which a cut may have left outside.
        let ahead = clip.fade_in_offset_ticks.min(old_start);
        let new_in_offset = span(old_start - ahead, old_start)
            + scaled(clip.fade_in_offset_ticks - ahead, self.old, self.new);
        let in_seen = clip.fade_in_ticks.saturating_sub(clip.fade_in_offset_ticks);
        let new_in = new_in_offset + span(old_start, old_start.saturating_add(in_seen));
        let new_out_offset = span(old_end, old_end.saturating_add(clip.fade_out_offset_ticks));
        let out_seen = clip
            .fade_out_ticks
            .saturating_sub(clip.fade_out_offset_ticks);
        let new_out = new_out_offset + span(old_end.saturating_sub(out_seen), old_end);
        if rest.abs() > 1e-9 {
            clip.offset_secs = (clip.offset_secs + rest * rate).max(0.0);
            for take in &mut clip.takes {
                take.offset_secs = (take.offset_secs + rest * rate).max(0.0);
            }
        }
        clip.start_tick = start;
        clip.length_ticks = end - start;
        clip.fade_in_offset_ticks = new_in_offset;
        clip.fade_in_ticks = new_in;
        clip.fade_out_offset_ticks = new_out_offset;
        clip.fade_out_ticks = new_out;
        clip.clamp_fades();
    }

    fn move_midi(&self, clip: &mut Clip) {
        let old_start = clip.start_tick;
        let start = self.tick(old_start);
        let end = self.tick(old_start.saturating_add(clip.length_ticks));
        let shown = |local: u64| -> u64 {
            self.tick(old_start.saturating_add(local))
                .saturating_sub(start)
        };
        // Trimmed events count from where the clip once started.
        let origin = old_start as i64 - clip.offset_ticks as i64;
        let new_origin = self.tick_before(origin);
        let hidden = |local: u64| -> u64 {
            (self.tick_before(origin.saturating_add(local as i64)) - new_origin).max(0) as u64
        };
        let notes = |notes: &mut Vec<MidiNote>, at: &dyn Fn(u64) -> u64| {
            for note in notes {
                let end = at(note.start_tick.saturating_add(note.duration_ticks));
                note.start_tick = at(note.start_tick);
                note.duration_ticks = end.saturating_sub(note.start_tick).max(1);
            }
        };
        let controls = |points: &mut Vec<MidiControlPoint>, at: &dyn Fn(u64) -> u64| {
            for point in points {
                point.tick = at(point.tick);
            }
        };
        notes(&mut clip.notes, &shown);
        controls(&mut clip.control_events, &shown);
        for take in &mut clip.takes {
            notes(&mut take.notes, &shown);
            controls(&mut take.control_events, &shown);
        }
        notes(&mut clip.trimmed_notes, &hidden);
        controls(&mut clip.trimmed_control_events, &hidden);
        for take in &mut clip.trimmed_takes {
            notes(&mut take.notes, &hidden);
            controls(&mut take.control_events, &hidden);
        }
        for source in &mut clip.sources {
            source.start = new_origin - self.tick_before(origin - source.start);
        }
        clip.offset_ticks = hidden(clip.offset_ticks);
        clip.start_tick = start;
        clip.length_ticks = end.saturating_sub(start).max(1);
    }

    /// Keeps a lane's value at every moment. A straight ramp stays straight
    /// in time, which takes extra points where the tempo changes inside it.
    fn move_lane(&self, lane: &mut AutomationLane) {
        /// Finer than a fader shows.
        const CLOSE: f32 = 0.001;
        if lane.points.is_empty() {
            return;
        }
        let before = std::mem::take(&mut lane.points);
        let value = |tick: u64| automation_value(&before, tick).unwrap_or(0.0);
        for (i, point) in before.iter().enumerate() {
            let tick = self.tick(point.tick);
            lane.points.push(AutomationPoint { tick, ..*point });
            let Some(next) = before.get(i + 1) else {
                continue;
            };
            let reach = (next.value - point.value).abs();
            let to = self.tick(next.tick);
            if reach <= CLOSE || to <= tick + 1 {
                continue;
            }
            // Try the ramp as it is, and split it only where it strays.
            let was = |tick: u64| -> u64 {
                let secs = self.new.tick_to_seconds(tick) - self.shift;
                self.old.seconds_to_tick(secs).clamp(point.tick, next.tick)
            };
            let changes: Vec<u64> = self.new.change_ticks_between(tick, to).collect();
            let straight = [
                *lane.points.last().unwrap_or(point),
                AutomationPoint { tick: to, ..*next },
            ];
            let strays = |at: u64| {
                (automation_value(&straight, at).unwrap_or(0.0) - value(was(at))).abs()
                    > CLOSE * reach.max(1.0)
            };
            let old_changes = self
                .old
                .change_ticks_between(point.tick, next.tick)
                .map(|t| self.tick(t));
            let mut cuts: Vec<u64> = changes.into_iter().chain(old_changes).collect();
            cuts.sort_unstable();
            cuts.dedup();
            if !cuts.iter().any(|&at| strays(at)) {
                continue;
            }
            if point.curve.abs() >= 1e-3 {
                // A bent ramp has no exact pieces: follow it closely.
                let steps = 32.min(to - tick);
                cuts.extend((1..steps).map(|k| tick + (to - tick) * k / steps));
                cuts.sort_unstable();
                cuts.dedup();
            }
            if let Some(last) = lane.points.last_mut() {
                last.curve = 0.0;
            }
            for at in cuts.into_iter().filter(|&at| at > tick && at < to) {
                lane.points.push(AutomationPoint {
                    tick: at,
                    value: value(was(at)),
                    curve: 0.0,
                });
            }
        }
        // Points a tick apart can meet. The later one holds from there on.
        lane.points.dedup_by(|later, earlier| {
            let same = later.tick == earlier.tick;
            if same {
                *earlier = *later;
            }
            same
        });
    }
}

/// A stretch from before the song, at the opening tempos.
fn scaled(ticks: u64, old: &TempoMap, new: &TempoMap) -> u64 {
    (ticks as f64 * new.base_bpm() / old.base_bpm()).round() as u64
}

#[cfg(test)]
mod tests;
