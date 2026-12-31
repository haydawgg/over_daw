//! The beats as shown, and what a hand can do to them.

use daw_transcribe::beats::{Beat, BeatFinder, SURE};

/// Two beats can't be closer than this.
const CLOSEST: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Mark {
    /// Seconds from the start of the run.
    pub secs: f64,
    pub sure: bool,
    /// Put there by hand: the grid must meet it.
    pub by_hand: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Marks {
    pub list: Vec<Mark>,
    /// A beat that starts a bar. The others follow from it.
    pub downbeat: usize,
    /// Whether that was chosen, or guessed.
    pub downbeat_by_hand: bool,
}

/// What to say about how the beats were found.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Verdict {
    Clear,
    /// Doubtful stretches, in seconds.
    Places(Vec<(f64, f64)>),
    Unclear,
}

impl Marks {
    pub fn found(beats: &[Beat], fixed: &[f64]) -> Self {
        Self {
            list: beats
                .iter()
                .map(|beat| Mark {
                    secs: beat.secs,
                    sure: beat.sure >= SURE,
                    by_hand: fixed.contains(&beat.secs),
                })
                .collect(),
            downbeat: 0,
            downbeat_by_hand: false,
        }
    }

    pub fn fixed(&self) -> Vec<f64> {
        self.list
            .iter()
            .filter(|m| m.by_hand)
            .map(|m| m.secs)
            .collect()
    }

    /// Beats a minute, by the typical gap.
    pub fn bpm(&self) -> Option<f64> {
        let mut gaps: Vec<f64> = self
            .list
            .windows(2)
            .map(|m| m[1].secs - m[0].secs)
            .collect();
        gaps.sort_by(f64::total_cmp);
        gaps.get(gaps.len() / 2).map(|gap| 60.0 / gap)
    }

    pub fn verdict(&self) -> Verdict {
        let sure = self.list.iter().filter(|m| m.sure).count();
        if sure * 5 < self.list.len() * 2 {
            return Verdict::Unclear;
        }
        let mut places: Vec<(f64, f64)> = Vec::new();
        let mut run: Option<(usize, usize)> = None;
        let mut close = |run: &mut Option<(usize, usize)>| {
            // One odd beat is easy to see and hear. A stretch needs saying.
            if let Some((from, to)) = run.take()
                && to - from >= 1
            {
                places.push((self.list[from].secs, self.list[to].secs));
            }
        };
        for (i, mark) in self.list.iter().enumerate() {
            if mark.sure {
                close(&mut run);
            } else {
                run = Some((run.map_or(i, |r| r.0), i));
            }
        }
        close(&mut run);
        if places.is_empty() {
            Verdict::Clear
        } else {
            Verdict::Places(places)
        }
    }

    /// The beat nearest to a moment.
    pub fn nearest(&self, secs: f64) -> Option<usize> {
        (0..self.list.len()).min_by(|&a, &b| {
            let away = |i: usize| (self.list[i].secs - secs).abs();
            away(a).total_cmp(&away(b))
        })
    }

    /// Every other beat, keeping the ones that start bars.
    pub fn halve(&mut self) {
        let keep = self.downbeat % 2;
        let mut i = 0;
        self.list.retain(|_| {
            i += 1;
            (i - 1) % 2 == keep
        });
        self.downbeat /= 2;
    }

    /// A beat between each two, on the attack played there if there is one.
    pub fn double(&mut self, finder: &BeatFinder) {
        self.list = self.split(2, finder);
        self.downbeat *= 2;
    }

    /// Moves every beat onto the next step between beats: halfway, or a
    /// third of the way when the beat falls into three.
    pub fn shift(&mut self, parts: usize, finder: &BeatFinder) {
        let count = self.list.len();
        self.list = self
            .split(parts, finder)
            .into_iter()
            .skip(1)
            .step_by(parts)
            .collect();
        for mark in &mut self.list {
            mark.by_hand = false;
        }
        self.downbeat = self.downbeat.min(count.saturating_sub(2));
    }

    fn split(&self, parts: usize, finder: &BeatFinder) -> Vec<Mark> {
        let mut out = Vec::with_capacity(self.list.len() * parts);
        for pair in self.list.windows(2) {
            let gap = (pair[1].secs - pair[0].secs) / parts as f64;
            out.push(pair[0]);
            for k in 1..parts {
                let guess = pair[0].secs + gap * k as f64;
                let secs = finder
                    .attack_near(guess, (gap * 0.2).min(0.05))
                    .filter(|s| (s - guess).abs() < gap * 0.3)
                    .unwrap_or(guess);
                out.push(Mark {
                    secs,
                    sure: pair[0].sure && pair[1].sure,
                    by_hand: false,
                });
            }
        }
        out.extend(self.list.last());
        out
    }

    /// Puts a beat at `secs`, as near as its neighbors allow.
    pub fn move_to(&mut self, i: usize, secs: f64) {
        let from = i
            .checked_sub(1)
            .and_then(|i| self.list.get(i))
            .map_or(0.0, |m| m.secs + CLOSEST);
        let to = self
            .list
            .get(i + 1)
            .map_or(f64::INFINITY, |m| m.secs - CLOSEST);
        if let Some(mark) = self.list.get_mut(i)
            && from <= to
        {
            *mark = Mark {
                secs: secs.clamp(from, to),
                sure: true,
                by_hand: true,
            };
        }
    }

    /// Adds a beat, if there is room for one.
    pub fn add(&mut self, secs: f64) -> Option<usize> {
        let i = self.list.partition_point(|m| m.secs < secs);
        let clear = |m: Option<&Mark>| m.is_none_or(|m| (m.secs - secs).abs() >= CLOSEST);
        if !clear(i.checked_sub(1).and_then(|i| self.list.get(i))) || !clear(self.list.get(i)) {
            return None;
        }
        self.list.insert(
            i,
            Mark {
                secs,
                sure: true,
                by_hand: true,
            },
        );
        if i <= self.downbeat && self.list.len() > 1 {
            self.downbeat += 1;
        }
        Some(i)
    }

    pub fn remove(&mut self, i: usize) {
        if i >= self.list.len() || self.list.len() <= 2 {
            return;
        }
        self.list.remove(i);
        if i < self.downbeat {
            self.downbeat -= 1;
        }
        self.downbeat = self.downbeat.min(self.list.len() - 1);
    }

    /// Bars start at beat `i`, and every bar's length either way.
    pub fn start_bar_at(&mut self, i: usize, bar: usize) {
        self.downbeat = i % bar.max(1);
        self.downbeat_by_hand = true;
    }

    /// Moves the bar lines along by whole beats.
    pub fn slide_bars(&mut self, by: isize, bar: usize) {
        let bar = bar.max(1) as isize;
        let next = (self.downbeat as isize + by).rem_euclid(bar) as usize;
        self.start_bar_at(next.min(self.list.len().saturating_sub(1)), bar as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(count: usize) -> Marks {
        Marks {
            list: (0..count)
                .map(|i| Mark {
                    secs: 0.5 + i as f64 * 0.6,
                    sure: true,
                    by_hand: false,
                })
                .collect(),
            downbeat: 2,
            downbeat_by_hand: false,
        }
    }

    #[test]
    fn halving_keeps_the_bar_lines() {
        for downbeat in 0..4 {
            let mut m = marks(17);
            m.downbeat = downbeat;
            let secs = m.list[downbeat].secs;
            m.halve();
            assert_eq!(m.list[m.downbeat].secs, secs);
            assert!((m.bpm().unwrap() - 50.0).abs() < 1e-6);
        }
    }

    #[test]
    fn beats_move_between_their_neighbors_and_carry_the_bar_line() {
        let mut m = marks(9);
        m.move_to(4, 9.0);
        assert!((m.list[4].secs - (m.list[5].secs - CLOSEST)).abs() < 1e-9);
        assert!(m.list[4].by_hand);
        let bar = m.list[2].secs;
        assert_eq!(m.add(0.8), Some(1));
        assert_eq!(m.list[m.downbeat].secs, bar);
        assert_eq!(m.add(0.81), None, "too close to the last one");
        m.remove(1);
        assert_eq!(m.list[m.downbeat].secs, bar);
        m.slide_bars(-3, 4);
        assert_eq!(m.downbeat, 3);
        m.start_bar_at(6, 4);
        assert_eq!((m.downbeat, m.downbeat_by_hand), (2, true));
    }

    #[test]
    fn doubtful_stretches_are_named_and_single_beats_are_not() {
        let mut m = marks(30);
        assert_eq!(m.verdict(), Verdict::Clear);
        m.list[4].sure = false;
        assert_eq!(m.verdict(), Verdict::Clear);
        for mark in &mut m.list[10..15] {
            mark.sure = false;
        }
        let Verdict::Places(places) = m.verdict() else {
            panic!("{:?}", m.verdict());
        };
        assert_eq!(places, vec![(m.list[10].secs, m.list[14].secs)]);
        for mark in &mut m.list {
            mark.sure = false;
        }
        assert_eq!(m.verdict(), Verdict::Unclear);
    }
}
