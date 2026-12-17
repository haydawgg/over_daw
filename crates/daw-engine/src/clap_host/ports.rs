//! Audio port mapping, capability inspection, sample sanitizing and transport events.

use super::*;

#[allow(clippy::type_complexity)]
/// `(channel_count, is_main)` per audio port, in the plug-in's port order.
pub(super) type PortLayout = Vec<(usize, bool)>;

/// Which of a plug-in's audio ports carry the track's stereo signal, decided once at
/// activation from the port flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PortMap {
    /// Port carrying the main signal (left only when `right` is set).
    pub(super) main: Option<usize>,
    /// Mono port carrying the right channel when stereo is split across two ports.
    pub(super) right: Option<usize>,
    /// Input only: the port fed from the routed sidechain source.
    pub(super) sidechain: Option<usize>,
}

impl PortMap {
    /// The port flagged `IS_MAIN` is the main one (port 0 when none is). Two leading mono
    /// ports with no main flag are read as a stereo pair split across ports; with a flag,
    /// the first other input port is the sidechain.
    pub(super) fn of(layout: &[(usize, bool)], input: bool) -> Self {
        if layout.is_empty() {
            return Self::default();
        }
        let flagged = layout.iter().position(|&(_, is_main)| is_main);
        let split = flagged.is_none() && matches!(layout, [(1, _), (1, _), ..]);
        let main = flagged.unwrap_or(0);
        let right = split.then_some(1);
        let sidechain = input
            .then(|| (0..layout.len()).find(|&port| port != main && Some(port) != right))
            .flatten();
        Self {
            main: Some(main),
            right,
            sidechain,
        }
    }
}

/// Copies a stereo source into `port`; a mono port hears both sides (an L-only feed
/// would drop everything panned right). Missing input reads as silence.
#[inline]
pub(super) fn feed_port(port: &mut [Vec<f32>], left: &[f32], right: &[f32], frames: usize) {
    if let [mono] = port {
        let n = frames.min(left.len()).min(right.len());
        for ((out, l), r) in mono[..n].iter_mut().zip(&left[..n]).zip(&right[..n]) {
            *out = 0.5 * (l + r);
        }
        mono[n..frames].fill(0.0);
    } else {
        for (buffer, input) in port.iter_mut().zip([left, right]) {
            let n = frames.min(input.len());
            buffer[..n].copy_from_slice(&input[..n]);
            buffer[n..frames].fill(0.0);
        }
    }
}

pub(super) fn inspect_plugin_capabilities(
    instance: &mut PluginInstance<OverDawClapHost>,
    role: ClapPluginRole,
) -> Result<(PortLayout, PortLayout, bool, bool), ClapHostError> {
    let (audio_ports_ext, note_ports_ext) = instance.access_shared_handler(|h| {
        (
            *h.audio_ports.get().unwrap_or(&None),
            *h.note_ports.get().unwrap_or(&None),
        )
    });

    let handle = instance.plugin_handle();

    let layout = |input| -> Result<PortLayout, ClapHostError> {
        let Some(ext) = audio_ports_ext else {
            return Ok(if input && role == ClapPluginRole::Instrument {
                Vec::new()
            } else {
                vec![(2, true)]
            });
        };
        let count = ext.count(&handle, input);
        if count > MAX_AUDIO_PORTS as u32 {
            return Err(ClapHostError::InvalidInput(
                "Too many CLAP audio ports".into(),
            ));
        }
        let mut buf = AudioPortInfoBuffer::new();
        (0..count)
            .map(|i| {
                let port = ext.get(&handle, i, input, &mut buf).map(|info| {
                    (
                        info.channel_count as usize,
                        info.flags.contains(AudioPortFlags::IS_MAIN),
                    )
                });
                port.filter(|(n, _)| (1..=MAX_PLUGIN_CHANNELS).contains(n))
                    .ok_or_else(|| {
                        ClapHostError::InvalidInput("Unsupported CLAP channel layout".into())
                    })
            })
            .collect()
    };
    let inputs = layout(true)?;
    let outputs = layout(false)?;

    let mut supports_clap_notes = role == ClapPluginRole::Instrument;
    let mut supports_midi_notes = false;

    if let Some(ext) = note_ports_ext {
        let note_in_count = ext.count(&handle, true);
        if note_in_count > 0 {
            let mut buf = NotePortInfoBuffer::new();
            if let Some(info) = ext.get(&handle, 0, true, &mut buf) {
                supports_clap_notes = info.supported_dialects.supports(NoteDialect::Clap);
                supports_midi_notes = info.supported_dialects.supports(NoteDialect::Midi);
                if !supports_clap_notes && !supports_midi_notes {
                    supports_clap_notes = info
                        .preferred_dialect
                        .is_none_or(|d| d == NoteDialect::Clap);
                }
            }
        } else if role.is_effect() {
            supports_clap_notes = false;
            supports_midi_notes = false;
        }
    }

    Ok((inputs, outputs, supports_clap_notes, supports_midi_notes))
}

/// Ceiling for plug-in output (+24 dBFS, matching decoded media): a huge
/// finite sample from one plug-in must not overflow the feedback state of
/// effects downstream (e.g. a reverb's comb sum reaching `Inf`).
pub(super) const MAX_PLUGIN_SAMPLE: f32 = 16.0;

#[inline]
pub(super) fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-MAX_PLUGIN_SAMPLE, MAX_PLUGIN_SAMPLE)
    } else {
        0.0
    }
}

pub(crate) fn transport_event(ctx: AudioRenderContext<'_>, meter: &SignatureMap) -> TransportEvent {
    let tick = ctx
        .tempo_map
        .sample_to_tick_floor(ctx.start_sample, ctx.sample_rate);
    let signature = meter.at(tick);
    let numerator = signature.numerator.max(1);
    let denominator = signature.denominator.max(1);
    let sample_rate = f64::from(ctx.sample_rate.max(1));
    let time_at = |samples: u64| samples as f64 / sample_rate;
    let ppq = f64::from(PPQ);
    let beat = ctx
        .tempo_map
        .sample_to_tick_f64(ctx.start_sample, ctx.sample_rate)
        / ppq;
    let bar_number = meter.bar_index(tick);
    let loop_samples = ctx.loop_samples();
    let (loop_start, loop_end) = loop_samples.unwrap_or_default();
    let loop_beat = |tick: u64| loop_samples.map_or(0.0, |_| tick as f64 / ppq);
    let mut flags = TransportFlags::HAS_TEMPO
        | TransportFlags::HAS_BEATS_TIMELINE
        | TransportFlags::HAS_SECONDS_TIMELINE
        | TransportFlags::HAS_TIME_SIGNATURE;
    flags.set(TransportFlags::IS_PLAYING, ctx.playing);
    flags.set(TransportFlags::IS_LOOP_ACTIVE, loop_samples.is_some());
    TransportEvent {
        header: EventHeader::new_core(0, EventFlags::empty()),
        flags,
        song_pos_beats: BeatTime::from_float(beat),
        song_pos_seconds: SecondsTime::from_float(time_at(ctx.start_sample)),
        tempo: ctx
            .tempo_map
            .bpm_at_sample(ctx.start_sample, ctx.sample_rate),
        tempo_inc: 0.0,
        loop_start_beats: BeatTime::from_float(loop_beat(ctx.loop_region.start_tick)),
        loop_end_beats: BeatTime::from_float(loop_beat(ctx.loop_region.end_tick)),
        loop_start_seconds: SecondsTime::from_float(time_at(loop_start)),
        loop_end_seconds: SecondsTime::from_float(time_at(loop_end)),
        bar_start: BeatTime::from_float(meter.bar_tick(bar_number) as f64 / ppq),
        bar_number: bar_number.min(i32::MAX as u64) as i32,
        time_signature_numerator: u16::from(numerator),
        time_signature_denominator: u16::from(denominator),
    }
}
