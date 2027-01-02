//! Automatic crossfades on a single audio track.

/// Given one track's (start, exclusive end) bounds sorted by (start, clip
/// ID), return pairs of indices whose overlap produces an equal-power fade.
/// An immediate, strictly staggered pair keeps its historical fade. A clip
/// ending in time for the next transition must not hide that transition, but
/// do not guess a new nonadjacent fade if several voices could participate.
pub fn audio_crossfade_pairs(
    bounds: impl IntoIterator<Item = (u64, u64)>,
) -> impl Iterator<Item = (usize, usize)> {
    let mut bounds = bounds.into_iter().enumerate().peekable();
    // Start order, not end order. When we expose a predecessor, also discard
    // spent entries beneath it before asking whether a second voice survives.
    let mut active: Vec<(usize, u64, u64)> = Vec::new();
    std::iter::from_fn(move || {
        loop {
            let (i, (start, end)) = bounds.next()?;
            let expired = |&(_, _, prev_end): &(usize, u64, u64)| prev_end <= start;
            while active.last().is_some_and(expired) {
                active.pop();
            }
            let pair = active.pop().and_then(|prior @ (j, prev_start, prev_end)| {
                while active.last().is_some_and(expired) {
                    active.pop();
                }
                let unambiguous = active.is_empty()
                    && !bounds.peek().is_some_and(|(_, (next, _))| *next == start);
                active.push(prior);
                (prev_start < start && prev_end < end && (j + 1 == i || unambiguous))
                    .then_some((j, i))
            });
            active.push((i, start, end));
            if pair.is_some() {
                return pair;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_accents_do_not_hide_a_unique_transition() {
        let pairs: Vec<_> =
            audio_crossfade_pairs([(0, 100), (10, 35), (20, 30), (50, 130)]).collect();
        assert_eq!(pairs, [(0, 3)]);
    }

    #[test]
    fn do_not_infer_new_fades_for_ambiguous_stacks() {
        // Two still-playing candidates beneath an earlier completed overlay.
        assert!(
            audio_crossfade_pairs([(0, 100), (0, 85), (10, 25), (50, 130)])
                .next()
                .is_none()
        );
        // Two voices enter together; do not assign a new fade to one by ID.
        assert!(
            audio_crossfade_pairs([(0, 100), (10, 25), (50, 130), (50, 160)])
                .next()
                .is_none()
        );
        // Containment, simultaneous starts/ends and touching remain neutral.
        assert!(
            audio_crossfade_pairs([(0, 100), (0, 80), (10, 30), (80, 100), (100, 120)])
                .next()
                .is_none()
        );
        // Preserve the previous immediate-pair rule, even over a third layer.
        assert_eq!(
            audio_crossfade_pairs([(0, 110), (10, 80), (25, 140)]).collect::<Vec<_>>(),
            [(1, 2)]
        );
    }
}
