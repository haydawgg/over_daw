use clack_host::process::ProcessStatus;

use super::*;
impl Processor {
    pub(super) fn process_audio_impl<S: plughost_core::Sample>(
        &self,
        context: &plughost_core::BlockContext,
        input: &[&[S]],
        output: &mut [&mut [S]],
        automation: &[plughost_core::ParameterChange],
        events: &plughost_core::Events,
        produced: &mut plughost_core::Events,
    ) -> Result<(), ClapError> {
        produced.clear();
        // The plugin's events are admitted straight into `produced`, within its reserved room.
        produced.reserve_block();
        let mut engine = lock(&self.engine);
        if engine.processor.is_none() && engine.reactivating.is_some() {
            for channel in output.iter_mut() {
                channel.fill(S::default());
            }
            return Ok(());
        }
        let Engine {
            processor: Some(processor),
            prepared: Some(prepared),
            restart_deferred,
            mpe,
            ..
        } = &mut *engine
        else {
            return Err(ClapError::NotPrepared);
        };
        // A restart requested during an earlier block is reported from the next one, unless it
        // is deferred; the owning thread prepares the plugin again.
        if !*restart_deferred
            && processor.access_shared_handler(|shared| {
                shared.restart_requested.load(Ordering::Relaxed)
                    || shared.latency_changed.load(Ordering::Relaxed)
            })
        {
            return Err(ClapError::RestartRequired);
        }
        if S::FORMAT != prepared.config.sample_format {
            return Err(ClapError::Input(
                plughost_core::InputError::AudioSampleFormat,
            ));
        }
        plughost_core::internal::validate_block(
            context,
            prepared.config.sample_rate,
            automation.len(),
            events,
            |port| prepared.event_inputs.get(port).copied().flatten().is_some(),
        )
        .map_err(ClapError::Input)?;
        let frames = context.frames;
        // Explicit bus preparation flattens every active port; main-bus preparation uses main ports.
        let all_buses = prepared.audio_config.is_some();
        let (main_inputs, main_outputs) = if all_buses {
            prepared.buffers.active_channels()
        } else {
            (
                prepared.main_input.map_or(0, |i| prepared.inputs[i]),
                prepared.main_output.map_or(0, |i| prepared.outputs[i]),
            )
        };
        if !plughost_core::internal::buffers_fit(
            input,
            output,
            (main_inputs, main_outputs),
            frames,
            prepared.config.max_block_size,
        ) {
            return Err(ClapError::Input(plughost_core::InputError::AudioBuffers));
        }
        if !plughost_core::internal::changes_fit(automation, frames) {
            return Err(ClapError::Input(plughost_core::InputError::Automation));
        }
        if frames == 0 {
            return Ok(());
        }

        prepared.automation.clear();
        for change in automation {
            let parameter = prepared.parameters.get(change.id).ok_or(ClapError::Input(
                plughost_core::InputError::UnknownParameter { id: change.id },
            ))?;
            parameter
                .info
                .automation_value(change.value)
                .map_err(ClapError::Input)?;
            let plain = parameter
                .plain(change.value)
                .ok_or(ClapError::ParameterResult)?;
            prepared
                .automation
                .push((change.offset as u32, parameter.native, plain));
        }
        let transport = context
            .transport
            .map(|value| super::super::transport::event(value, prepared.config.sample_rate))
            .transpose()?;
        let next_time = prepared
            .steady_time
            .checked_add(frames as u64)
            .filter(|time| *time <= i64::MAX as u64)
            .ok_or(ClapError::Input(plughost_core::InputError::Transport))?;
        // Starting can fail without processing anything. Keep host edits queued until it
        // succeeds so the next block can retry them.
        let started = in_audio_context(|| {
            let _call = crate::float_mode::PluginCall::enter();
            processor.ensure_processing_started()
        })
        .map_err(ClapError::Process)?;
        // Host edits apply from the start of the block, so they come before the notes. They stay
        // queued until the plugin has processed the block.
        let input_events_buffer = &mut prepared.input_events;
        input_events_buffer.clear();
        // A plugin that asked to be processed or flushed may have been woken between blocks.
        let (woken, edits) = started.access_shared_handler(|shared| {
            let flush = shared.flush_requested.swap(false, Ordering::Relaxed);
            let process = shared.process_requested.swap(false, Ordering::Relaxed);
            let edits = shared.copy_pending(|id, value| {
                if let Some(id) = ClapId::from_raw(id) {
                    input_events_buffer.parameter(0, id, value);
                }
            });
            (flush || process, edits)
        });
        for &(offset, id, value) in &prepared.automation {
            input_events_buffer.parameter(offset, id, value);
        }
        let mut undelivered_system = 0;
        // The MPE state the block's events change becomes the state once the plugin processed it.
        if let Some(converter) = prepared.mpe.as_mut() {
            converter.begin();
        }
        for event in events {
            let Some(&Some(dialects)) = prepared.event_inputs.get(event.port) else {
                continue;
            };
            // With MPE on, a port that takes MIDI with MPE gets the notes that came as MIDI as
            // MIDI too, in one stream with the expressions; notes that came as note events, with
            // their IDs and expressions, stay CLAP notes. A port that takes CLAP notes and not
            // MIDI with MPE gets them as CLAP notes with IDs and their gestures as expressions.
            let midi = matches!(event.data, plughost_core::EventData::Midi(_));
            let dialects = if *mpe && midi && dialects.supports(NoteDialect::MidiMpe) {
                dialects.difference(NoteDialects::CLAP)
            } else {
                dialects
            };
            let expanded = &mut prepared.expanded;
            expanded.clear();
            let converted = input_events::expresses_mpe(dialects)
                && prepared
                    .mpe
                    .as_mut()
                    .is_some_and(|converter| converter.convert(&event, expanded));
            // A bend or an expression without an ID becomes one event per note it reaches.
            if (if converted { expanded.len() } else { 1 }) > input_events_buffer.room() {
                return Err(ClapError::Input(plughost_core::InputError::EventCapacity));
            }
            if converted {
                for event in expanded.iter() {
                    input_events_buffer.note(event, dialects);
                }
                continue;
            }
            if input_events::InputBuffer::drops_system_message(&event, dialects) {
                undelivered_system += 1;
            }
            input_events_buffer.note(&event, dialects);
        }
        input_events_buffer.sort();
        let parameter_events =
            started.access_shared_handler(|shared| shared.parameter_events.clone());
        let mut output_events_buffer = output_events::ProcessOutput {
            parameters: events::ParameterOutput {
                parameters: &prepared.parameters,
                queue: &parameter_events,
            },
            events: produced,
            sounding: &mut prepared.sounding,
            ledger: &mut prepared.ledger,
            frames,
            refused: 0,
            unconvertible: 0,
        };

        let buffers = prepared.buffers.typed::<S>()?;
        let (inputs, outputs) = (&mut buffers.inputs, &mut buffers.outputs);
        inputs.begin(frames);
        outputs.begin(frames);
        inputs.copy_input(input, prepared.main_input, all_buses);
        // SAFETY: NativeBuffers owns all sample arrays and pointer tables, selected only after
        // verifying S is exactly f32/f64. They remain alive for the synchronous process call.
        let input_audio = unsafe {
            clack_host::process::audio_buffers::InputAudioBuffers::from_raw_buffers(
                &inputs.raw,
                frames as u32,
            )
        };
        // SAFETY: as for the inputs above, NativeBuffers owns every array and table, alive across
        // the process call.
        let mut output_audio = unsafe {
            clack_host::process::audio_buffers::OutputAudioBuffers::from_raw_buffers(
                &mut outputs.raw,
                frames as u32,
            )
        };
        let input_events = InputEvents::from_buffer(input_events_buffer);
        let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);
        let steady_time = prepared.steady_time;
        // The block goes to the plugin now; its dropped system messages do not.
        if undelivered_system > 0 {
            started.access_shared_handler(|shared| {
                shared.add_undelivered_system_messages(undelivered_system)
            });
        }
        // Whether the plugin gets nothing new but its input: no events and no edits.
        let quiet = !woken && events.is_empty() && automation.is_empty() && edits.is_empty();
        let result = in_audio_context(|| {
            let processed = {
                let _call = crate::float_mode::PluginCall::enter();
                started.process(
                    &input_audio,
                    &mut output_audio,
                    &input_events,
                    &mut output_events,
                    Some(steady_time),
                    transport.as_ref(),
                )
            };
            processed.map_err(ClapError::Process)
        });
        if result.is_ok() {
            if let Some(converter) = prepared.mpe.as_mut() {
                converter.commit();
            }
            processor.access_shared_handler(|shared| {
                shared.forget_delivered(edits);
                shared.blocks.fetch_add(1, Ordering::Relaxed);
            });
        }
        prepared.steady_time = next_time;
        if processor
            .access_shared_handler(|shared| shared.tail_changed.swap(false, Ordering::Relaxed))
        {
            prepared.tail = read_tail(processor);
        }
        let (refused, unconvertible) = output_events_buffer.finish();
        prepared.refused += refused;
        if unconvertible > 0 {
            processor.access_shared_handler(|shared| {
                shared.add_unconvertible_output_events(unconvertible)
            });
        }
        let status = result?;
        // Plugins push events in time order; the sort only enforces it.
        produced.sort_by_offset();
        outputs.copy_output(output, prepared.main_output, all_buses);
        // A plugin that returned SLEEP needs no processing until an event comes or its input
        // varies, so meanwhile its output stays as it was.
        let watched = prepared.asleep && quiet;
        let inputs = input.len().min(prepared.last_samples.len());
        let (last_input, last_output) = prepared.last_samples.split_at_mut(inputs);
        let input_held = held(input.iter().copied(), last_input, watched, 0.0);
        let output_held = held(
            output.iter().map(|channel| &**channel),
            last_output,
            watched,
            SLEEP_TOLERANCE,
        );
        prepared.asleep = status == ProcessStatus::Sleep;
        processor.access_shared_handler(|shared| {
            if watched && input_held && !output_held {
                shared.add_broken_status(false);
            }
            if status == ProcessStatus::Tail && shared.extensions().tail.is_none() {
                shared.add_broken_status(true);
            }
        });
        Ok(())
    }
}

/// How far a sleeping plugin's output may move from where it slept, the -96 dBFS that rendering
/// counts as silence: a plugin may sleep once its tail falls below its own threshold of silence
/// and, processed again, play on below it.
const SLEEP_TOLERANCE: f64 = plughost_core::internal::SILENCE;

/// Keeps the last sample of each of `channels` in `last`, and with `compare` returns whether each
/// channel stayed within `tolerance` of the last sample it had before throughout; `false`
/// without it.
fn held<'a, S: plughost_core::Sample>(
    channels: impl Iterator<Item = &'a [S]>,
    last: &mut [f64],
    compare: bool,
    tolerance: f64,
) -> bool {
    let mut held = compare;
    for (channel, last) in channels.zip(last) {
        held = held
            && channel.iter().all(|sample| {
                let sample = sample.to_f64();
                sample == *last
                    || (sample - *last).abs() <= tolerance
                    || sample.is_nan() && last.is_nan()
            });
        if let Some(sample) = channel.last() {
            *last = sample.to_f64();
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_within_the_sleep_tolerance_of_where_it_slept_is_held() {
        let mut last = [1e-7];
        assert!(held(
            [&[0.0f32][..]].into_iter(),
            &mut last,
            true,
            SLEEP_TOLERANCE
        ));
        // -100 dBFS, below the silence the plugin slept in.
        let mut last = [0.0];
        assert!(held(
            [&[1e-5f32][..]].into_iter(),
            &mut last,
            true,
            SLEEP_TOLERANCE
        ));
        let mut last = [0.0];
        assert!(!held(
            [&[1e-3f32][..]].into_iter(),
            &mut last,
            true,
            SLEEP_TOLERANCE
        ));
        let mut last = [f64::INFINITY];
        assert!(held(
            [&[f32::INFINITY][..]].into_iter(),
            &mut last,
            true,
            SLEEP_TOLERANCE
        ));
    }
}
