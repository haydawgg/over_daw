//! Shared level-meter ballistics: instant attack, a constant fall in dB, and
//! peak-hold ticks that wait before falling at the same rate.
//!
//! An exponential fall on linear amplitude drops ~72 dB/s at a 0.12 s time
//! constant, so a 60 dB meter empties in under a second and flickers. A fixed
//! dB rate reads steadily at every level, and one function keeps the transport,
//! mixer and other meters consistent.

/// How fast bars and hold ticks fall, in dB per second.
pub(crate) const FALL_DB_PER_SEC: f32 = 20.0;
/// How long a peak-hold tick stays put before it starts to fall.
pub(crate) const HOLD_SECS: f32 = 1.2;
/// Below this a level snaps to zero, so a falling meter settles in finite time
/// (the meters draw -60 dB as empty).
const FLOOR_GAIN: f32 = 0.000_316; // -70 dB

/// Falls `level` toward `input` at [`FALL_DB_PER_SEC`]; a louder `input` jumps up at once.
#[must_use]
pub(crate) fn fall(level: f32, input: f32, dt_secs: f32) -> f32 {
    let input = if input.is_finite() {
        input.max(0.0)
    } else {
        0.0
    };
    if input >= level {
        return input;
    }
    let fallen = level * 10_f32.powf(-FALL_DB_PER_SEC * dt_secs.max(0.0) / 20.0);
    let fallen = if fallen < FLOOR_GAIN { 0.0 } else { fallen };
    fallen.max(input)
}

/// A peak-hold tick: latches new peaks, holds them for [`HOLD_SECS`], then falls.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PeakHold {
    pub(crate) level: f32,
    timer: f32,
}

impl PeakHold {
    /// Advances the hold by `dt_secs` with the newest `input` peak.
    pub(crate) fn update(&mut self, input: f32, dt_secs: f32) {
        if input.is_finite() && input >= self.level && input > 0.0 {
            self.level = input;
            self.timer = HOLD_SECS;
        } else if self.timer > 0.0 {
            self.timer = (self.timer - dt_secs.max(0.0)).max(0.0);
        } else {
            self.level = fall(self.level, input, dt_secs);
        }
    }

    /// Latches `input` if it is a new peak, without advancing time.
    pub(crate) fn latch(&mut self, input: f32) {
        if input.is_finite() && input >= self.level && input > 0.0 {
            self.level = input;
            self.timer = HOLD_SECS;
        }
    }

    /// The tick is still visible, so the meter needs more frames.
    #[must_use]
    pub(crate) fn active(&self) -> bool {
        self.level > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fall_jumps_up_and_drops_at_a_constant_db_rate() {
        assert_eq!(fall(0.1, 0.8, 0.016), 0.8);
        let level = fall(1.0, 0.0, 0.5);
        let db = 20.0 * level.log10();
        assert!((db + 10.0).abs() < 1e-3, "{db}");
        // From 0 dB to silence in about 3.5 s, then exactly zero.
        assert!(fall(1.0, 0.0, 3.4) > 0.0);
        assert_eq!(fall(1.0, 0.0, 3.6), 0.0);
        assert_eq!(fall(0.5, 0.2, 10.0), 0.2, "never below the input");
        assert_eq!(fall(0.5, f32::NAN, 10.0), 0.0);
    }

    #[test]
    fn hold_waits_then_falls_to_zero() {
        let mut hold = PeakHold::default();
        assert!(!hold.active());
        hold.update(0.5, 0.016);
        hold.update(0.0, 1.0);
        assert_eq!(hold.level, 0.5, "still holding");
        hold.update(0.0, 0.3);
        hold.update(0.0, 0.1);
        assert!(hold.level < 0.5, "falls after the hold time");
        for _ in 0..400 {
            hold.update(0.0, 0.016);
        }
        assert!(!hold.active());
        hold.update(0.9, 0.016);
        assert_eq!(hold.level, 0.9, "a new peak latches");
    }
}
