//! Variable-sized render slices, transport, notes and automation for the helper.

use super::*;

pub(super) fn transport_event(t: &TransportEvent, rate: f64) -> ph::Transport {
    let sample = |time: SecondsTime| (time.to_float() * rate).round() as i64;
    let mut pos = ph::Transport::new(
        sample(t.song_pos_seconds),
        t.flags.contains(TransportFlags::IS_PLAYING),
    );
    pos.beat_position = Some(t.song_pos_beats.to_float());
    pos.bar_position = Some(ph::BarPosition::new(t.bar_start.to_float(), t.bar_number));
    pos.time_signature = Some(ph::TimeSignature::new(
        t.time_signature_numerator,
        t.time_signature_denominator,
    ));
    pos.tempo = Some(t.tempo);
    if t.flags.contains(TransportFlags::IS_LOOP_ACTIVE) {
        pos.loop_region = Some(ph::LoopRegion::new(
            t.loop_start_beats.to_float(),
            t.loop_end_beats.to_float(),
            sample(t.loop_start_seconds),
            sample(t.loop_end_seconds),
        ));
    }
    pos
}

impl Audio {
    pub(in crate::clap_host) fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
    pub(in crate::clap_host) fn edit(&mut self) {
        self.edited = true;
        self.shared.pending.store(true, Ordering::Release);
        self.shared.dirty.store(true, Ordering::Release);
    }
    pub(in crate::clap_host) fn reset(&mut self) {
        self.release = true;
        self.output.iter_mut().for_each(|b| b.fill(0.));
        if let Endpoint::Offline(chain) = &self.endpoint
            && chain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reset()
                .is_err()
        {
            self.shared.failed.store(true, Ordering::Release);
        }
    }
    fn release_notes(&mut self, offset: usize) {
        for note in self.held.drain(..) {
            self.events
                .push_within_capacity(ph::Event::new(offset, ph::EventData::Choke(note)));
        }
    }

    // The bridge transports absolute normalized changes. Keep modulation
    // separate so successive deltas never accumulate into the base value.
    fn parameter(&mut self, id: Option<ClapId>, value: f64, offset: usize, modulation: bool) {
        let Some(id) = id.map(|v| v.get()) else {
            return;
        };
        let Ok(i) = self.ranges.binary_search_by_key(&id, |v| v.id) else {
            return;
        };
        let p = &mut self.ranges[i];
        if modulation {
            p.modulation = value;
        } else {
            p.base = value;
        }
        let normalized = normalize(p.base + p.modulation, p.min, p.max);
        let change = ph::ParameterChange::new(u64::from(id), offset, normalized);
        if let Some(last) = self.changes.last_mut()
            && last.change.id == change.id
            && last.change.offset == offset
        {
            last.change = change;
        } else if self.changes.len() + self.events.len() < ph::MAX_BLOCK_EVENTS - RELEASE_RESERVE {
            self.changes.push(ph::AutomationEvent::new(0, change));
        }
    }

    fn event(&mut self, event: &UnknownEvent, offset: usize) {
        use ph::{Event, EventData, Note};
        let Some(event) = event.as_core_event() else {
            return;
        };
        let event = match event {
            CoreEventSpace::ParamValue(p) => {
                self.parameter(p.param_id(), p.value(), offset, false);
                return;
            }
            CoreEventSpace::ParamMod(p) => {
                self.parameter(p.param_id(), p.amount(), offset, true);
                return;
            }
            _ if !self.notes => return,
            CoreEventSpace::NoteOn(n) => {
                if self.events.len() + self.changes.len() >= ph::MAX_BLOCK_EVENTS - RELEASE_RESERVE
                    || self.held.len() == self.held.capacity()
                {
                    return;
                }
                let note = Note::new(
                    n.channel().into_specific().unwrap_or(0) as u8,
                    n.key().into_specific().unwrap_or(0) as u8,
                    n.velocity(),
                )
                .with_id(n.note_id().into_specific().unwrap_or(0));
                self.held.push(note);
                Event::new(offset, EventData::NoteOn(note))
            }
            CoreEventSpace::NoteOff(n) => {
                let note = Note::new(
                    n.channel().into_specific().unwrap_or(0) as u8,
                    n.key().into_specific().unwrap_or(0) as u8,
                    n.velocity(),
                )
                .with_id(n.note_id().into_specific().unwrap_or(0));
                self.held.retain(|v| v.id != note.id);
                Event::new(offset, EventData::NoteOff(note))
            }
            CoreEventSpace::NoteChoke(_) => {
                self.release_notes(offset);
                return;
            }
            CoreEventSpace::Midi(m) => Event::midi(offset, m.data()),
            _ => return,
        };
        if self.events.len() + self.changes.len() < ph::MAX_BLOCK_EVENTS {
            self.events.push_within_capacity(event);
        }
    }

    fn submit(&mut self, frames: usize) -> bool {
        let mut context = ph::BlockContext::new(frames);
        context.transport = self.transport;
        let inputs = self.input.each_ref().map(|b| &b[..frames]);
        let mut outputs = self.output.each_mut().map(|b| &mut b[..frames]);
        let input = &inputs[..self.main + self.side];
        let output = &mut outputs[..self.channels];
        let mut completed = true;
        let ok = match &mut self.endpoint {
            Endpoint::Live(rt) => {
                let result = rt.process_audio_f32(
                    &context,
                    input,
                    output,
                    &self.changes,
                    &self.events,
                    &mut self.produced,
                );
                completed = matches!(result, Ok(ph::RealtimeOutput::Processed));
                result.is_ok()
            }
            Endpoint::Offline(chain) => chain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .process_audio_f32(
                    &context,
                    input,
                    output,
                    &self.changes,
                    &self.events,
                    &mut self.produced,
                )
                .is_ok(),
        };
        self.changes.clear();
        self.events.clear();
        if !ok {
            self.shared.failed.store(true, Ordering::Release);
            return false;
        }
        if self.awaiting && !self.edited && completed {
            self.awaiting = false;
            self.shared.pending.store(false, Ordering::Release);
        }
        if self.edited {
            self.edited = false;
            self.awaiting = matches!(self.endpoint, Endpoint::Live(_));
            self.shared.pending.store(self.awaiting, Ordering::Release);
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::clap_host) fn process(
        &mut self,
        events: &EventBuffer,
        transport: Option<&TransportEvent>,
        left: &[f32],
        right: &[f32],
        side: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        bypassed: bool,
    ) -> bool {
        if self.failed() {
            return false;
        }
        let live = matches!(self.endpoint, Endpoint::Live(_));
        let frames = out_l.len();
        let quantum = if live { self.output[0].len() } else { frames };
        let mut start = 0;
        let mut events = events.iter().peekable();
        while start < frames {
            let pos = self.position;
            let end = frames.min(start + quantum - pos);
            if pos == 0 {
                self.transport = transport.and_then(|t| {
                    transport_event(t, self.rate)
                        .advanced(start, self.rate)
                        .ok()
                });
            }
            if std::mem::take(&mut self.release) {
                self.release_notes(pos);
            }
            while let Some(&ev) = events.peek() {
                let time = ev.header().time() as usize;
                if time >= end {
                    break;
                }
                self.event(ev, pos + time.saturating_sub(start));
                events.next();
            }
            let fill = |buf: &mut [Vec<f32>], l: &[f32], r: &[f32]| {
                for i in start..end {
                    let j = pos + i - start;
                    let l = l.get(i).copied().unwrap_or_default();
                    let r = r.get(i).copied().unwrap_or_default();
                    if buf.len() == 2 {
                        buf[0][j] = l;
                        buf[1][j] = r;
                    } else if buf.len() == 1 {
                        buf[0][j] = (l + r) * 0.5;
                    }
                }
            };
            let main = if bypassed {
                (&[][..], &[][..])
            } else {
                (left, right)
            };
            fill(&mut self.input[..self.main], main.0, main.1);
            let (sc_l, sc_r) = side.unwrap_or_default();
            fill(
                &mut self.input[self.main..self.main + self.side],
                sc_l,
                sc_r,
            );
            let copy = |output: &[Vec<f32>; 2], l: &mut [f32], r: &mut [f32], channels: usize| {
                for i in start..end {
                    l[i] = sanitize_sample(output[0][pos + i - start]);
                    r[i] = sanitize_sample(output[channels - 1][pos + i - start]);
                }
            };
            // One quantum to assemble variable slices, one for the helper.
            // Offline callers wait for the exact block with no pipeline delay.
            if live {
                copy(&self.output, out_l, out_r, self.channels);
            }
            self.position += end - start;
            if self.position == quantum {
                self.position = 0;
                if !self.submit(quantum) {
                    return false;
                }
            }
            if !live {
                copy(&self.output, out_l, out_r, self.channels);
            }
            start = end;
        }
        true
    }
}
