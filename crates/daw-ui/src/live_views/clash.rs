//! Which tracks are loud in the same part of the spectrum at the same time.
use daw_core::{FIELD_BAND_EDGES, FIELD_BANDS, SharedTelemetry};
use std::collections::BTreeMap;

pub(super) type Bands = [f32; FIELD_BANDS];

/// How long the picture averages over: long enough to read, short enough to
/// answer a fader.
const AVERAGE_SECS: f32 = 1.0;
/// Quieter shared sound than this is not worth moving a fader for (dBFS).
const QUIET_DB: f32 = -45.0;
/// The quieter track must keep within this much of the louder one. Beyond it
/// one simply leads.
const NEAR_DB: f32 = 9.0;
/// Panned further apart than this, two sounds above the bass stay separate.
const APART: f32 = 0.6;
const SHOWN: usize = 3;

#[derive(Default)]
pub(super) struct ClashMeter {
    /// Average power by track.
    levels: BTreeMap<u64, Bands>,
    /// Average power both tracks reach in the same instant, by pair.
    shared: BTreeMap<(u64, u64), Bands>,
    last: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Clash {
    pub(super) tracks: (u64, u64),
    pub(super) band: usize,
    /// `0` just noticeable to `1` plainly in the way.
    pub(super) strength: f32,
}

pub(super) fn db(power: f32) -> f32 {
    10.0 * power.max(1e-12).log10()
}

pub(super) fn band_name(band: usize) -> String {
    let name = ["Sub", "Bass", "Low mids", "Mids", "Highs"][band];
    let edge = |hz: f32| {
        if hz >= 1_000.0 {
            format!("{:.0} kHz", hz / 1_000.0)
        } else {
            format!("{hz:.0}")
        }
    };
    let (low, high) = (FIELD_BAND_EDGES[band], FIELD_BAND_EDGES[band + 1]);
    let unit = if high < 1_000.0 { " Hz" } else { "" };
    format!("{name} {}–{}{unit}", edge(low), edge(high))
}

impl ClashMeter {
    /// Takes the newest levels of `ids` from the engine.
    pub(super) fn update(&mut self, telemetry: &SharedTelemetry, ids: &[u64], now: f64) {
        let fresh: Vec<_> = ids
            .iter()
            .map(|&id| telemetry.take_field_bands(id))
            .collect();
        // A frame can fall between two audio blocks: keep what is there.
        if ids.is_empty() || fresh.iter().any(Option::is_some) || now - self.last > 0.25 {
            let now_playing: Vec<_> = ids
                .iter()
                .zip(fresh)
                .map(|(&id, bands)| (id, bands.unwrap_or_default()))
                .collect();
            self.push(&now_playing, now);
        }
    }

    fn push(&mut self, tracks: &[(u64, Bands)], now: f64) {
        let dt = ((now - self.last) as f32).clamp(0.0, 0.5);
        self.last = now;
        let keep = (-dt / AVERAGE_SECS).exp();
        let average = |old: &mut Bands, new: &Bands| {
            for (old, new) in old.iter_mut().zip(new) {
                *old = *old * keep + *new * (1.0 - keep);
            }
        };
        let live = |id: &u64| tracks.iter().any(|(t, _)| t == id);
        self.levels.retain(|id, _| live(id));
        self.shared.retain(|(a, b), _| live(a) && live(b));
        for (i, (a, first)) in tracks.iter().enumerate() {
            average(self.levels.entry(*a).or_default(), first);
            for (b, second) in &tracks[i + 1..] {
                let both = std::array::from_fn(|band| first[band].min(second[band]));
                average(self.shared.entry((*a, *b)).or_default(), &both);
            }
        }
    }

    pub(super) fn levels(&self, id: u64) -> Option<&Bands> {
        self.levels.get(&id)
    }

    /// The worst clashes, one band per pair. `pan` places each track.
    pub(super) fn clashes(&self, pan: impl Fn(u64) -> f32) -> Vec<Clash> {
        let mut found: Vec<Clash> = self
            .shared
            .iter()
            .filter_map(|(&(a, b), shared)| {
                let (first, second) = (self.levels.get(&a)?, self.levels.get(&b)?);
                (0..FIELD_BANDS)
                    .filter(|&band| band < 2 || (pan(a) - pan(b)).abs() < APART)
                    .filter_map(|band| {
                        let both = db(shared[band]);
                        let under = db(first[band].max(second[band])) - both;
                        (both > QUIET_DB && under < NEAR_DB).then(|| Clash {
                            tracks: (a, b),
                            band,
                            strength: ((both - QUIET_DB) / 25.0).clamp(0.0, 1.0)
                                * (1.0 - 0.6 * under / NEAR_DB),
                        })
                    })
                    .max_by(|x, y| x.strength.total_cmp(&y.strength))
            })
            .collect();
        found.sort_by(|x, y| y.strength.total_cmp(&x.strength));
        found.truncate(SHOWN);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: f32 = 0.05;

    fn run(frame: impl Fn(usize) -> Vec<(u64, Bands)>) -> ClashMeter {
        let mut meter = ClashMeter::default();
        for i in 0..300 {
            meter.push(&frame(i), 1.0 + i as f64 / 60.0);
        }
        meter
    }

    fn only(band: usize, power: f32) -> Bands {
        std::array::from_fn(|b| if b == band { power } else { 0.0 })
    }

    #[test]
    fn a_kick_and_bass_together_clash_but_taking_turns_does_not() {
        let together = run(|_| vec![(1, only(0, LOUD)), (2, only(0, LOUD))]);
        let found = together.clashes(|_| 0.0);
        assert_eq!((found[0].tracks, found[0].band), ((1, 2), 0));
        // Bass has no direction: panning apart does not help it.
        assert_eq!(together.clashes(|id| id as f32 * 2.0 - 3.0).len(), 1);

        let turns = run(|i| {
            let kick = (i / 15) % 2 == 0;
            let level = |on| only(0, if on { LOUD } else { 0.0 });
            vec![(1, level(kick)), (2, level(!kick))]
        });
        assert!(
            turns.clashes(|_| 0.0).is_empty(),
            "the bass ducks for the kick"
        );
    }

    #[test]
    fn quiet_distant_or_led_pairs_are_left_alone() {
        let mids = run(|_| vec![(1, only(3, LOUD)), (2, only(3, LOUD))]);
        assert_eq!(mids.clashes(|_| 0.0).len(), 1);
        assert!(
            mids.clashes(|id| id as f32 * 2.0 - 3.0).is_empty(),
            "panned apart"
        );
        let led = run(|_| vec![(1, only(3, LOUD)), (2, only(3, LOUD / 20.0))]);
        assert!(led.clashes(|_| 0.0).is_empty(), "one clearly leads");
        let quiet = run(|_| vec![(1, only(0, 1e-6)), (2, only(0, 1e-6))]);
        assert!(quiet.clashes(|_| 0.0).is_empty());
        let many = run(|_| (1..=5).map(|id| (id, only(0, LOUD))).collect());
        assert_eq!(many.clashes(|_| 0.0).len(), SHOWN);
    }

    #[test]
    fn bands_are_named_with_their_range() {
        assert_eq!(band_name(0), "Sub 30–90 Hz");
        assert_eq!(band_name(3), "Mids 500–2 kHz");
        assert_eq!(band_name(4), "Highs 2 kHz–8 kHz");
    }
}
