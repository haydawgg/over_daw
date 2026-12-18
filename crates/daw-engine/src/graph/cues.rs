//! Transient performance navigation. Deadlines use the monotonic render-frame
//! clock, so a song loop wrapping under a pending cue cannot lose its launch.
use super::*;

#[derive(Default)]
pub(super) struct CueState {
    pending: Option<(u64, u64, u64, u64)>, // deadline frame, request, start, end
    pub(super) retired: u64,
    pub(super) launched: u64,
    pub(super) original_loop: Option<LoopRegion>,
}

fn until_bar(ctx: AudioRenderContext<'_>, meter: &SignatureMap) -> Option<u64> {
    let sample = ctx.start_sample;
    let tick = ctx.tempo_map.sample_to_tick_floor(sample, ctx.sample_rate);
    let mut bar = meter.bar_index(tick).saturating_add(1);
    // Rounding a bar tick to a frame can put that frame at the preceding
    // fractional tick. An arm on the downbeat always targets the following bar.
    if ctx.tick_to_sample(meter.bar_tick(bar)) <= sample {
        bar = bar.saturating_add(1);
    }
    let next = ctx.tick_to_sample(meter.bar_tick(bar));
    if let Some((lo, hi)) = ctx.loop_samples()
        && next > hi
    {
        let t = ctx.loop_region.start_tick;
        let i = meter.bar_index(t);
        let first = meter.bar_tick(if meter.bar_tick(i) == t {
            i
        } else {
            i.saturating_add(1)
        });
        let after_wrap = ctx.tick_to_sample(first);
        // A partial-bar loop that contains no downbeat has no valid launch.
        if after_wrap >= hi {
            return None;
        }
        return Some(
            hi.saturating_sub(sample)
                .saturating_add(after_wrap.saturating_sub(lo)),
        );
    }
    next.checked_sub(sample)
}

impl AudioEngine {
    pub(super) fn cancel_cue(&mut self) {
        if let Some((_, token, _, _)) = self.cues.pending.take() {
            self.cues.retired = token;
        }
    }
    pub(super) fn end_cue_session(&mut self) {
        self.cancel_cue();
        if let Some(old) = self.cues.original_loop.take() {
            self.sequencer.set_loop_enabled(false);
            self.sequencer.set_loop_range(old.start_tick, old.end_tick);
            self.sequencer.set_loop_enabled(old.enabled);
        }
    }
    pub(super) fn hold_cue(&mut self, range: Option<(u64, u64)>) {
        self.end_cue_session();
        let ctx = self.sequencer.render_context();
        if let Some((start, end)) = range
            && end > start
            && !ctx.loop_region.enabled
            && (ctx.tick_to_sample(start)..ctx.tick_to_sample(end)).contains(&ctx.start_sample)
        {
            self.cues.original_loop = Some(ctx.loop_region);
            self.sequencer.set_loop_range(start, end);
            self.sequencer.set_loop_enabled(true);
        }
    }
    pub(super) fn queue_cue(&mut self, token: u64, start: u64, end: u64) {
        self.cancel_cue();
        let ctx = self.sequencer.render_context();
        let playable = !ctx.loop_region.enabled
            || self.cues.original_loop.is_some()
            || (ctx.loop_region.start_tick..ctx.loop_region.end_tick).contains(&start);
        if token != 0
            && end > start
            && ctx.playing
            && playable
            && let Some(frames) = until_bar(ctx, &self.mixer.signature)
        {
            self.cues.pending = Some((
                self.sample_position.saturating_add(frames),
                token,
                start,
                end,
            ));
        } else {
            self.cues.retired = token;
        }
    }
    pub(super) fn frames_until_cue(&mut self) -> usize {
        let Some((due, token, start, end)) = self.cues.pending else {
            return usize::MAX;
        };
        if due > self.sample_position {
            return usize::try_from(due - self.sample_position).unwrap_or(usize::MAX);
        }
        self.cues.pending = None;
        if self.cues.original_loop.is_some() {
            self.sequencer.set_loop_range(start, end);
        }
        self.sequencer.seek_tick(
            start,
            self.sequencer.applied_seek_generation(),
            &mut self.mixer,
        );
        self.mixer.reset_compensation();
        self.mixer.control_frames_left = 0;
        self.cues.launched = token;
        self.cues.retired = token;
        usize::MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;
    use daw_core::{SignaturePoint, TempoPoint, TimeSignature};
    const RATE: u32 = 9600;

    fn click_project() -> Project {
        let mut p = Project::demo_4bar();
        p.transport.loop_region.enabled = false;
        p.tracks.truncate(1);
        let id = p.tracks[0].id;
        let clip = p.tracks[0].clips[0].id;
        p.tracks[0].clips[0].notes.clear();
        p.tracks[0].clips[0].trimmed_notes.clear();
        p.add_note(id, clip, 69, 127, 6000, 700).unwrap();
        p
    }
    fn q(token: u64, start: u64, end: u64) -> Command {
        Command::QueueSection { token, start, end }
    }
    fn samples(e: &mut AudioEngine, n: usize) -> Vec<f32> {
        let mut out = vec![0.; n * 2];
        assert_no_alloc(|| e.render_interleaved_f32(&mut out, 2));
        out
    }
    #[test]
    fn native_cue_splits_at_mapped_frame_and_chases_real_song_audio() {
        let mut p = click_project();
        p.tempo_points = vec![TempoPoint {
            tick: 600,
            bpm: 78.,
        }];
        // This change truncates the first bar. Inside it, the next downbeat is 1600.
        p.signature_points = vec![SignaturePoint {
            tick: 1600,
            signature: TimeSignature {
                numerator: 3,
                denominator: 4,
            },
        }];
        let map = p.tempo_map();
        let due = map.tick_to_sample(1600, RATE) as usize;
        let (mut e, mut ch) = AudioEngine::from_project(RATE, &p);
        ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        samples(&mut e, 53);
        ch.cmd_tx.push(q(1, 3000, 3900)).unwrap();
        ch.cmd_tx.push(q(2, 6000, 7600)).unwrap(); // latest wins
        let before = samples(&mut e, due - 53 - 9);
        assert!(before.iter().all(|x| x.abs() < 1e-6));
        let mut buf = samples(&mut e, 1024);
        assert!(buf[..18].iter().all(|x| x.abs() < 1e-6));
        assert!(buf.split_off(18).iter().any(|x| x.abs() > 0.01));
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!((t.cue_retired, t.cue_launched), (2, 2));
        assert_eq!(t.playhead_sample, map.tick_to_sample(6000, RATE) + 1015);
    }
    #[test]
    fn native_cue_wraps_to_first_reachable_bar_and_keeps_project_loop() {
        let mut p = click_project();
        p.transport.loop_region = LoopRegion {
            enabled: true,
            start_tick: 200,
            end_tick: 5200,
        };
        let map = p.tempo_map();
        let (mut e, mut ch) = AudioEngine::from_project(RATE, &p);
        ch.cmd_tx
            .push(Command::SeekTick {
                tick: 4800,
                generation: 1,
            })
            .unwrap();
        ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        ch.cmd_tx.push(q(1, 4000, 4500)).unwrap();
        let to = |t| map.tick_to_sample(t, RATE);
        let distance = to(5200) - to(4800) + to(3840) - to(200);
        samples(&mut e, (distance + 17) as usize);
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!(t.cue_launched, 1);
        assert_eq!(t.playhead_sample, to(4000) + 17);
        assert_eq!(
            e.sequencer.render_context().loop_region,
            p.transport.loop_region
        );
        ch.cmd_tx.push(q(2, 5300, 6000)).unwrap();
        samples(&mut e, 8);
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!((t.cue_retired, t.cue_launched), (2, 1));
        ch.cmd_tx
            .push(Command::SetLoopRange {
                start_tick: 200,
                end_tick: 800,
            })
            .unwrap();
        ch.cmd_tx
            .push(Command::SeekTick {
                tick: 250,
                generation: 2,
            })
            .unwrap();
        ch.cmd_tx.push(q(3, 300, 500)).unwrap();
        samples(&mut e, 8);
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!((t.cue_retired, t.cue_launched), (3, 1));
    }
    #[test]
    fn native_cue_hold_follows_launch_restores_loop_and_cancels_on_seek_or_stop() {
        let p = click_project();
        let old = p.transport.loop_region;
        let (mut e, mut ch) = AudioEngine::from_project(RATE, &p);
        ch.cmd_tx.push(Command::SetPlaying(true)).unwrap();
        ch.cmd_tx
            .push(Command::HoldSection(Some((0, 3840))))
            .unwrap();
        ch.cmd_tx.push(q(1, 6000, 9500)).unwrap();
        samples(
            &mut e,
            p.tempo_map().tick_to_sample(3840, RATE) as usize + 8,
        );
        let t = ch.telemetry.read_and_reset_peaks();
        assert!(t.held_section.is_some());
        assert_eq!(t.cue_launched, 1);
        assert_eq!(e.sequencer.render_context().loop_region.start_tick, 6000);
        ch.cmd_tx.push(q(2, 4000, 5000)).unwrap();
        ch.cmd_tx.push(Command::CancelSection).unwrap();
        samples(&mut e, 16);
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!(t.cue_retired, 2);
        assert!(t.held_section.is_some());
        ch.cmd_tx.push(q(3, 4500, 5000)).unwrap();
        ch.cmd_tx
            .push(Command::SeekTick {
                tick: 200,
                generation: 1,
            })
            .unwrap();
        samples(&mut e, 32);
        assert_eq!(e.sequencer.render_context().loop_region, old);
        ch.cmd_tx.push(q(4, 3300, 4500)).unwrap();
        ch.cmd_tx
            .push(Command::StopAndRewind { generation: 2 })
            .unwrap();
        samples(&mut e, 32);
        let t = ch.telemetry.read_and_reset_peaks();
        assert_eq!((t.cue_retired, t.cue_launched), (4, 1));
        assert!(!t.playing && t.held_section.is_none());
    }
}
