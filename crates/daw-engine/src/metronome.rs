//! Sample-accurate metronome click and engine-timed recording count-in.
//!
//! The click is synthesized (decaying sine burst, accented on the downbeat) into a
//! pre-allocated block buffer and mixed post-FX so it never feeds the master delay.

use core::f32::consts::TAU;

use daw_core::{SignatureMap, TimeSignature, tick_to_sample};

use crate::sequencer::AudioRenderContext;

const ACCENT_HZ: f32 = 1_760.0;
const BEAT_HZ: f32 = 1_175.0;
const ACCENT_LEVEL: f32 = 1.0;
const BEAT_LEVEL: f32 = 0.62;
const CLICK_DECAY_SECS: f32 = 0.028;
const CLICK_MAX_SECS: f32 = 0.2;

#[derive(Debug, Clone, Copy)]
struct CountIn {
    remaining: u64,
    elapsed: u64,
    beat_samples: u64,
    beats_per_bar: u64,
}

/// Real-time metronome state. All buffers are allocated up front.
pub struct Metronome {
    sample_rate: u32,
    enabled: bool,
    gain: f32,
    phase: f32,
    phase_inc: f32,
    env: f32,
    env_decay: f32,
    level: f32,
    samples_left: u32,
    max_samples: u32,
    count_in: Option<CountIn>,
    count_in_finished: bool,
    buf: Vec<f32>,
    cursor: usize,
    /// Mono delay line so the click lines up with latency-compensated tracks.
    delay_line: Vec<f32>,
    delay_cursor: usize,
}

impl Metronome {
    /// Creates a metronome whose click can be delayed by up to `max_latency` frames.
    #[must_use]
    pub fn new(sample_rate: u32, max_block_frames: usize, max_latency: usize) -> Self {
        let sample_rate = sample_rate.max(1);
        let sr = sample_rate as f32;
        Self {
            sample_rate,
            enabled: false,
            gain: 0.5,
            phase: 0.0,
            phase_inc: 0.0,
            env: 0.0,
            env_decay: (-1.0 / (CLICK_DECAY_SECS * sr)).exp(),
            level: 0.0,
            samples_left: 0,
            max_samples: (CLICK_MAX_SECS * sr) as u32,
            count_in: None,
            count_in_finished: false,
            buf: vec![0.0; max_block_frames],
            cursor: 0,
            delay_line: vec![0.0; max_latency + 1],
            delay_cursor: 0,
        }
    }

    /// Enables the playback click and sets its linear level (`0.0..=1.0`).
    pub fn set_params(&mut self, enabled: bool, gain: f32) {
        self.enabled = enabled;
        if gain.is_finite() {
            self.gain = gain.clamp(0.0, 1.0);
        }
    }

    /// Starts an audible count-in of `beats` beats while the transport is stopped.
    pub fn start_count_in(&mut self, beats: u32, bpm: f64, signature: TimeSignature) {
        let beat_samples = tick_to_sample(signature.ticks_per_beat(), bpm, self.sample_rate).max(1);
        self.count_in_finished = false;
        self.count_in = (beats > 0).then_some(CountIn {
            remaining: beat_samples.saturating_mul(u64::from(beats)),
            elapsed: 0,
            beat_samples,
            beats_per_bar: u64::from(signature.numerator.max(1)),
        });
    }

    /// Drops clicks still waiting in the latency-alignment delay (e.g. after a stop).
    pub fn clear_delay(&mut self) {
        self.delay_line.fill(0.0);
    }

    /// Aborts a pending count-in without starting playback.
    pub fn cancel_count_in(&mut self) {
        self.count_in = None;
        self.count_in_finished = false;
    }

    /// Frames left in the active count-in, if any.
    #[must_use]
    pub fn count_in_remaining(&self) -> Option<u64> {
        self.count_in.map(|c| c.remaining)
    }

    /// Count-in beats still to sound (`0` when no count-in is running).
    #[must_use]
    pub fn count_in_beats_left(&self) -> u32 {
        self.count_in.map_or(0, |c| {
            u32::try_from(c.remaining.div_ceil(c.beat_samples)).unwrap_or(u32::MAX)
        })
    }

    /// Returns `true` once, right after the count-in has played its final frame.
    pub fn take_count_in_finished(&mut self) -> bool {
        std::mem::take(&mut self.count_in_finished)
    }

    /// Clears the click buffer before an engine sub-block is rendered.
    pub fn begin_block(&mut self, frames: usize) {
        let frames = frames.min(self.buf.len());
        self.buf[..frames].fill(0.0);
        self.cursor = 0;
    }

    /// Renders clicks for the next `frames` frames of the current sub-block.
    pub fn render(
        &mut self,
        frames: usize,
        ctx: Option<AudioRenderContext<'_>>,
        meter: &SignatureMap,
    ) {
        let frames = frames.min(self.buf.len().saturating_sub(self.cursor));
        if frames == 0 {
            return;
        }
        let start = self.cursor;
        self.cursor += frames;

        if let Some(mut count_in) = self.count_in {
            let n = (frames as u64).min(count_in.remaining) as usize;
            for i in 0..n {
                if count_in.elapsed.is_multiple_of(count_in.beat_samples) {
                    let beat = count_in.elapsed / count_in.beat_samples;
                    self.trigger(beat.is_multiple_of(count_in.beats_per_bar));
                }
                self.buf[start + i] = self.next_sample();
                count_in.elapsed += 1;
                count_in.remaining -= 1;
            }
            if count_in.remaining == 0 {
                self.count_in = None;
                self.count_in_finished = true;
            } else {
                self.count_in = Some(count_in);
            }
            for i in n..frames {
                self.buf[start + i] = self.next_sample();
            }
            return;
        }

        // Song-position clicks while playing.
        let mut next_click = None;
        if self.enabled
            && let Some(ctx) = ctx.filter(|ctx| ctx.playing)
        {
            next_click = Some(Self::first_beat_at_or_after(ctx, meter));
        }
        for i in 0..frames {
            if let Some((beat_sample, beat_index, ctx)) = next_click
                && ctx.start_sample + i as u64 >= beat_sample
            {
                self.trigger(meter.position(meter.beat_tick(beat_index)).beat == 1);
                let following = beat_index.saturating_add(1);
                next_click = Some((
                    ctx.tick_to_sample(meter.beat_tick(following)),
                    following,
                    ctx,
                ));
            }
            self.buf[start + i] = self.next_sample();
        }
    }

    /// Adds the rendered click into the stereo output, delayed by `latency` frames so it
    /// stays in time with tracks delayed for plug-in latency compensation.
    pub fn mix_into(&mut self, left: &mut [f32], right: &mut [f32], frames: usize, latency: usize) {
        let frames = frames.min(self.cursor).min(left.len()).min(right.len());
        let len = self.delay_line.len();
        let latency = latency.min(len - 1);
        for i in 0..frames {
            self.delay_line[self.delay_cursor] = self.buf[i];
            let read = (self.delay_cursor + len - latency) % len;
            let s = self.delay_line[read];
            self.delay_cursor = (self.delay_cursor + 1) % len;
            left[i] += s;
            right[i] += s;
        }
    }

    fn first_beat_at_or_after<'a>(
        ctx: AudioRenderContext<'a>,
        meter: &SignatureMap,
    ) -> (u64, u64, AudioRenderContext<'a>) {
        let tick = ctx
            .tempo_map
            .sample_to_tick_floor(ctx.start_sample, ctx.sample_rate);
        let mut beat = meter.beat_index(tick);
        let mut sample = ctx.tick_to_sample(meter.beat_tick(beat));
        if sample < ctx.start_sample {
            beat = beat.saturating_add(1);
            sample = ctx.tick_to_sample(meter.beat_tick(beat));
        }
        (sample, beat, ctx)
    }

    fn trigger(&mut self, accent: bool) {
        let hz = if accent { ACCENT_HZ } else { BEAT_HZ };
        self.phase = 0.0;
        self.phase_inc = hz / self.sample_rate as f32;
        self.env = 1.0;
        self.level = if accent { ACCENT_LEVEL } else { BEAT_LEVEL };
        self.samples_left = self.max_samples;
    }

    fn next_sample(&mut self) -> f32 {
        if self.samples_left == 0 {
            return 0.0;
        }
        self.samples_left -= 1;
        let out = (self.phase * TAU).sin() * self.env * self.level * self.gain;
        self.phase += self.phase_inc;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        self.env *= self.env_decay;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::{LoopRegion, TempoMap, TempoPoint};

    fn onsets(buf: &[f32]) -> Vec<usize> {
        // A click starts where the previous sample was silent and this one is non-zero,
        // or where the waveform restarts at phase 0 (sin(0) == 0, so look one sample ahead).
        let mut out = Vec::new();
        let mut silent_run = usize::MAX;
        for (i, s) in buf.iter().enumerate() {
            if s.abs() > 1e-6 {
                if silent_run > 64 {
                    out.push(i.saturating_sub(1));
                }
                silent_run = 0;
            } else {
                silent_run = silent_run.saturating_add(1);
            }
        }
        out
    }

    #[test]
    fn count_in_clicks_every_beat_then_reports_finished() {
        let sr = 48_000;
        let mut m = Metronome::new(sr, 8192, 0);
        // 120 BPM -> 24_000 samples per beat; 2 beats.
        m.start_count_in(2, 120.0, TimeSignature::FOUR_FOUR);
        let mut rendered = Vec::new();
        let mut finished_at = None;
        for block in 0..12 {
            m.begin_block(4800);
            let n = m
                .count_in_remaining()
                .map_or(4800, |r| (r as usize).min(4800));
            m.render(n, None, &SignatureMap::new(TimeSignature::FOUR_FOUR, &[]));
            if m.take_count_in_finished() {
                finished_at = Some(block * 4800 + n);
            }
            rendered.extend_from_slice(&m.buf[..n]);
        }
        assert_eq!(finished_at, Some(48_000));
        assert_eq!(onsets(&rendered), vec![0, 24_000]);
    }

    #[test]
    fn playback_crosses_a_meter_change_inside_a_block() {
        let tempo = TempoMap::constant(120.0);
        let ctx = AudioRenderContext {
            loop_wrapped: false,
            start_sample: 0,
            playing: true,
            loop_region: LoopRegion::default(),
            tempo_map: &tempo,
            sample_rate: 48000,
        };
        let meter = SignatureMap::new(
            TimeSignature::default(),
            &[daw_core::SignaturePoint {
                tick: 1440,
                signature: TimeSignature {
                    numerator: 3,
                    denominator: 8,
                },
            }],
        );
        let mut m = Metronome::new(48000, 60000, 0);
        m.set_params(true, 1.0);
        m.begin_block(60000);
        m.render(60000, Some(ctx), &meter);
        assert_eq!(onsets(&m.buf), vec![0, 24000, 36000, 48000]);
        assert_eq!(m.buf[1], m.buf[36001]);
    }

    #[test]
    fn playback_clicks_follow_beats_after_a_tempo_change_when_enabled() {
        let sr = 48_000;
        let map = TempoMap::new(
            120.0,
            &[TempoPoint {
                tick: 480,
                bpm: 60.0,
            }],
        );
        let ctx = AudioRenderContext {
            loop_wrapped: false,
            start_sample: 8_000,
            playing: true,
            loop_region: LoopRegion {
                enabled: false,
                ..LoopRegion::default()
            },
            tempo_map: &map,
            sample_rate: sr,
        };
        let mut m = Metronome::new(sr, 8192, 0);
        m.begin_block(8000);
        m.render(
            8000,
            Some(ctx),
            &SignatureMap::new(TimeSignature::FOUR_FOUR, &[]),
        );
        assert!(m.buf[..8000].iter().all(|s| *s == 0.0));

        m.set_params(true, 1.0);
        let mut rendered = Vec::new();
        for block in 0..10 {
            m.begin_block(8000);
            m.render(
                8000,
                Some(AudioRenderContext {
                    loop_wrapped: false,
                    start_sample: ctx.start_sample + block * 8000,
                    ..ctx
                }),
                &SignatureMap::new(TimeSignature::FOUR_FOUR, &[]),
            );
            rendered.extend_from_slice(&m.buf[..8000]);
        }
        // After the change at 12_000, beats land at song samples 36_000 and 84_000.
        assert_eq!(onsets(&rendered), vec![28_000, 76_000]);
    }

    #[test]
    fn click_is_delayed_by_plugin_latency_and_reports_beats_left() {
        let sr = 48_000;
        let mut m = Metronome::new(sr, 8192, 1_000);
        m.start_count_in(2, 120.0, TimeSignature::FOUR_FOUR);
        assert_eq!(m.count_in_beats_left(), 2);
        let mut left = vec![0.0_f32; 4_000];
        let mut right = vec![0.0_f32; 4_000];
        m.begin_block(4_000);
        m.render(
            4_000,
            None,
            &SignatureMap::new(TimeSignature::FOUR_FOUR, &[]),
        );
        m.mix_into(&mut left, &mut right, 4_000, 700);
        assert_eq!(onsets(&left), vec![700]);
        assert_eq!(left, right);
        // 24_000 - 4_000 frames left in beat 1 plus all of beat 2.
        assert_eq!(m.count_in_beats_left(), 2);
        for _ in 0..5 {
            m.begin_block(4_000);
            m.render(
                4_000,
                None,
                &SignatureMap::new(TimeSignature::FOUR_FOUR, &[]),
            );
        }
        assert_eq!(m.count_in_beats_left(), 1);
    }
}
