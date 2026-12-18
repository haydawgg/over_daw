//! Portable note expressions as VST3 note expression values. VST3 values are normalized; the
//! standard types map them to the portable plain ranges, and a plugin's own types to the range
//! its controller gives them. Pressure is VST3 poly pressure instead.

use plughost_core::ExpressionKind;
use vst3::Steinberg::Vst::NoteExpressionTypeID;
use vst3::Steinberg::Vst::NoteExpressionTypeIDs_::{
    kBrightnessTypeID, kCustomEnd, kCustomStart, kExpressionTypeID, kPanTypeID, kTuningTypeID,
    kVibratoTypeID, kVolumeTypeID,
};

/// The type of an expression, `None` for pressure.
pub(crate) fn type_id(kind: ExpressionKind) -> Option<NoteExpressionTypeID> {
    Some(match kind {
        ExpressionKind::Custom(id) => id,
        ExpressionKind::Volume => kVolumeTypeID,
        ExpressionKind::Pan => kPanTypeID,
        ExpressionKind::Tuning => kTuningTypeID,
        ExpressionKind::Vibrato => kVibratoTypeID,
        ExpressionKind::Expression => kExpressionTypeID,
        ExpressionKind::Brightness => kBrightnessTypeID,
        _ => return None,
    })
}

/// The expression of a standard type.
pub(crate) fn kind(type_id: NoteExpressionTypeID) -> Option<ExpressionKind> {
    ExpressionKind::ALL
        .into_iter()
        .find(|&kind| self::type_id(kind) == Some(type_id))
}

/// Whether `type_id` is one of a plugin's own types.
pub(crate) fn custom(type_id: NoteExpressionTypeID) -> bool {
    (kCustomStart as NoteExpressionTypeID..=kCustomEnd as NoteExpressionTypeID).contains(&type_id)
}

/// The expression a controller maps a gesture to: a standard type or one of its own.
pub(crate) fn mapped_kind(type_id: NoteExpressionTypeID) -> Option<ExpressionKind> {
    kind(type_id).or_else(|| custom(type_id).then_some(ExpressionKind::Custom(type_id)))
}

/// The normalized ranges a controller gives its own note expressions, by event bus: for each, the
/// channel, type and range. A channel the controller lists none for has channel 0's.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Ranges {
    pub buses: Vec<Vec<(u8, NoteExpressionTypeID, f64, f64)>>,
}

impl Ranges {
    /// The normalized value of the plugin's own expression `type_id` at `value` (0..=1) across its
    /// range on `bus` and `channel`, or across 0..=1 when the controller gives it none.
    pub fn normalized(
        &self,
        bus: usize,
        channel: u8,
        type_id: NoteExpressionTypeID,
        value: f64,
    ) -> f64 {
        let ranges = self.buses.get(bus).map_or(&[][..], Vec::as_slice);
        let find = |channel: u8| {
            ranges
                .iter()
                .find(|range| range.0 == channel && range.1 == type_id)
        };
        match find(channel).or_else(|| find(0)) {
            Some(&(_, _, minimum, maximum)) => minimum + value * (maximum - minimum),
            None => value,
        }
    }
}

/// The normalized value of a plain one: volume is `4 × normalized` (0.25 is unity gain), tuning is
/// `240 × (normalized − 0.5)` semitones, and the others are already normalized.
pub(crate) fn normalized(kind: ExpressionKind, value: f64) -> f64 {
    match kind {
        ExpressionKind::Volume => value / 4.0,
        ExpressionKind::Tuning => value / 240.0 + 0.5,
        _ => value,
    }
}

pub(crate) fn plain(kind: ExpressionKind, normalized: f64) -> f64 {
    match kind {
        ExpressionKind::Volume => normalized * 4.0,
        ExpressionKind::Tuning => (normalized - 0.5) * 240.0,
        _ => normalized,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_types_round_trip_through_normalized_values() {
        for kind in ExpressionKind::ALL {
            let Some(id) = type_id(kind) else {
                assert_eq!(kind, ExpressionKind::Pressure);
                continue;
            };
            assert_eq!(super::kind(id), Some(kind));
            let range = kind.range();
            assert_eq!(normalized(kind, *range.start()), 0.0, "{kind:?}");
            assert_eq!(normalized(kind, *range.end()), 1.0, "{kind:?}");
            assert_eq!(plain(kind, 0.5), (range.start() + range.end()) / 2.0);
        }
        assert_eq!(normalized(ExpressionKind::Volume, 1.0), 0.25);
        assert_eq!(normalized(ExpressionKind::Tuning, 12.0), 0.55);
    }

    #[test]
    fn a_plugin_s_own_types_are_mapped_and_take_their_range() {
        let own = kCustomStart as NoteExpressionTypeID + 1;
        assert_eq!(mapped_kind(own), Some(ExpressionKind::Custom(own)));
        assert_eq!(mapped_kind(kTuningTypeID), Some(ExpressionKind::Tuning));
        // Text and phoneme types, and the invalid type, are none.
        assert_eq!(mapped_kind(7), None);
        assert_eq!(mapped_kind(NoteExpressionTypeID::MAX), None);
        let ranges = Ranges {
            buses: vec![vec![(0, own, 0.2, 0.6), (3, own, 0.5, 1.0)]],
        };
        // A channel without a range of its own has channel 0's.
        assert_eq!(ranges.normalized(0, 3, own, 0.5), 0.75);
        assert_eq!(ranges.normalized(0, 5, own, 0.5), 0.4);
        // Without a range, the value is the normalized value.
        assert_eq!(ranges.normalized(1, 0, own, 0.5), 0.5);
        assert_eq!(ranges.normalized(0, 0, own + 1, 0.25), 0.25);
    }
}
