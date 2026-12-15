//! Only link clips with matching timeline bounds. Never guess when stacked
//! clips overlap or a member is frozen. The caller commits one frame edit.
use super::*;

pub(super) fn members(p: &Project, track: u64, id: u64) -> Option<Vec<(u64, u64)>> {
    let source = p.track(track)?;
    let clip = p.audio_clip(track, id)?;
    let mut result = vec![(track, id)];
    if source.is_frozen() {
        return None;
    }
    if source.edit_group != 0 {
        for t in p
            .tracks
            .iter()
            .filter(|t| t.edit_group == source.edit_group)
        {
            if t.is_frozen() {
                return None;
            }
            let mut matches = t
                .audio_clips
                .iter()
                .filter(|c| (c.start_tick, c.length_ticks) == (clip.start_tick, clip.length_ticks));
            let matched = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            if t.id != track {
                result.push((t.id, matched.id));
            }
        }
    }
    Some(result)
}

pub(super) fn link_selection(p: &Project, group: &mut Vec<ClipRef>) -> bool {
    let original_len = group.len();
    for i in 0..original_len {
        let (t, c) = group[i];
        if let SelectedClip::Audio(id) = c {
            let Some(linked) = members(p, t, id) else {
                return false;
            };
            for (t, id) in linked {
                let item = (t, SelectedClip::Audio(id));
                if !group.contains(&item) {
                    group.push(item);
                }
            }
        }
    }
    true
}

pub(super) const LINK_WARNING: &str = "Linked audio needs one matching, unfrozen clip and take on every track. Check Edit group in the inspector.";

pub(super) fn swipe_ready(
    p: &Project,
    track: u64,
    clips: &[(u64, usize, usize)],
    index: usize,
    start: u64,
    end: u64,
) -> bool {
    if p.track(track).is_none_or(|t| t.edit_group == 0) {
        return true;
    }
    clips.iter().all(|&(id, active, _)| {
        if p.audio_clip(track, id)
            .is_none_or(|c| c.start_tick >= end || c.end_tick() <= start)
        {
            return true;
        }
        members(p, track, id).is_some_and(|group| {
            group.iter().all(|&(t, c)| {
                p.audio_clip(t, c)
                    .is_some_and(|c| c.takes.len() > index && c.active_take == active)
            })
        })
    })
}

pub(super) fn linked_take(
    p: &mut Project,
    t: u64,
    id: u64,
    index: usize,
    range: Option<(u64, u64)>,
    out: &mut TimelineOutput,
) -> bool {
    let Some(ids) = members(p, t, id).filter(|ids| {
        ids.iter().all(|&(track, clip)| {
            p.audio_clip(track, clip)
                .is_some_and(|c| index < c.takes.len())
        })
    }) else {
        out.status = Some(LINK_WARNING.into());
        return false;
    };
    let mut changed = false;
    for (track, clip) in ids {
        changed |= match range {
            Some((a, b)) => p.comp_audio_take_range(track, clip, index, a, b),
            None => p.set_audio_clip_take(track, clip, index),
        };
    }
    changed
}

pub(super) fn linked_trim(
    p: &mut Project,
    t: u64,
    id: u64,
    left: bool,
    start: u64,
    length: u64,
    out: &mut TimelineOutput,
) -> bool {
    let Some(ids) = members(p, t, id) else {
        out.status = Some(LINK_WARNING.into());
        return false;
    };
    let mut trial = p.clone();
    for (track, clip) in ids {
        let c = SelectedClip::Audio(clip);
        if left && c.trim_start_tick(p, track, start) != Some(start) {
            out.status = Some("One linked recording has too little audio before this edge".into());
            return false;
        }
        if !(if left {
            c.trim_start(&mut trial, track, start)
        } else {
            trial.resize_audio_clip(track, clip, length)
                && trial
                    .audio_clip(track, clip)
                    .is_some_and(|c| c.length_ticks == length)
        }) {
            return false;
        }
    }
    *p = trial;
    true
}

pub(super) fn linked_split(
    p: &mut Project,
    t: u64,
    c: SelectedClip,
    tick: u64,
    out: &mut TimelineOutput,
) -> Option<SelectedClip> {
    let SelectedClip::Audio(id) = c else {
        return c.split(p, t, tick);
    };
    let Some(ids) = members(p, t, id) else {
        out.status = Some(LINK_WARNING.into());
        return None;
    };
    let mut trial = p.clone();
    let mut selected = None;
    for (track, clip) in ids {
        let right = SelectedClip::Audio(clip).split(&mut trial, track, tick)?;
        if t == track {
            selected = Some(right)
        }
    }
    *p = trial;
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linked_comp_trim_and_split_stay_aligned_and_refuse_mismatches() {
        let mut p = Project::demo_4bar();
        let tracks = [p.tracks[0].id, p.add_track("Room").unwrap()];
        let ids = tracks.map(|t| {
            p.track_mut(t).unwrap().edit_group = 1;
            let id = p
                .add_audio_clip(t, "drums", format!("{t}.wav"), 0, 3840)
                .unwrap();
            p.audio_clip_mut(t, id).unwrap().takes = (0..2)
                .map(|n| daw_core::AudioTake {
                    name: format!("{n}"),
                    file_path: format!("{t}.wav"),
                    offset_secs: 2. * n as f64,
                })
                .collect();
            id
        });
        let mut out = TimelineOutput::default();
        let mut mismatch = p.clone();
        mismatch
            .audio_clip_mut(tracks[1], ids[1])
            .unwrap()
            .takes
            .pop();
        let before = mismatch.clone();
        assert!(!linked_take(
            &mut mismatch,
            tracks[0],
            ids[0],
            1,
            Some((960, 1920)),
            &mut out
        ));
        assert_eq!(before, mismatch);
        assert!(linked_take(
            &mut p,
            tracks[0],
            ids[0],
            1,
            Some((960, 1920)),
            &mut out
        ));
        let shape = |p: &Project, t| {
            p.track(t)
                .unwrap()
                .audio_clips
                .iter()
                .map(|c| (c.start_tick, c.length_ticks, c.active_take, c.offset_secs))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&p, tracks[0]), shape(&p, tracks[1]));
        assert_eq!(shape(&p, tracks[0])[1].2, 1);
        assert!(linked_trim(
            &mut p, tracks[0], ids[0], true, 120, 840, &mut out
        ));
        linked_split(
            &mut p,
            tracks[0],
            SelectedClip::Audio(ids[0]),
            480,
            &mut out,
        )
        .unwrap();
        assert_eq!(shape(&p, tracks[0]), shape(&p, tracks[1]));
        assert_eq!(p.tracks[0].audio_clips.len(), 4);
    }
}
