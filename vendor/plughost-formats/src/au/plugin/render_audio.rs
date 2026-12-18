//! Prepared AU buffers with a call-scoped pull block for immutable caller input.
use std::ptr::NonNull;

use block2::{DynBlock, RcBlock, StackBlock};
use objc2_audio_toolbox::{
    AUAudioFrameCount, AudioUnitRenderActionFlags, kAudioUnitErr_NoConnection,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp, AudioTimeStampFlags};
use objc2_foundation::NSInteger;

use super::super::buffers::{BufferList, buffers_of};
use super::audio::BusBuffer;
use super::{AuError, Prepared, PullInput, Render};

pub(super) struct Buffers {
    input_buses: Vec<Option<BusBuffer>>,
    samples: Vec<Vec<f32>>,
    sources: Vec<*mut f32>,
    outputs: Vec<(BusBuffer, BufferList)>,
    scratch: Option<Scratch>,
}

/// An output the unit renders into host storage that nothing reads, so that it renders while
/// every output is off.
struct Scratch {
    bus: BusBuffer,
    list: BufferList,
    /// Each channel's `maximum` samples, one after another.
    samples: Vec<f32>,
    maximum: usize,
}

impl Buffers {
    pub fn new(
        inputs: Vec<BusBuffer>,
        outputs: Vec<BusBuffer>,
        scratch: Option<BusBuffer>,
        maximum: usize,
    ) -> Result<Self, AuError> {
        let channels = inputs.iter().map(|bus| bus.channels.len()).sum();
        let mut input_buses = vec![None; inputs.last().map_or(0, |bus| bus.index + 1)];
        for bus in inputs {
            let index = bus.index;
            input_buses[index] = Some(bus);
        }
        let samples = (0..channels)
            .map(|_| {
                let mut samples = Vec::new();
                samples
                    .try_reserve_exact(maximum)
                    .map_err(|_| AuError::ProcessingStorage)?;
                Ok(samples)
            })
            .collect::<Result<_, AuError>>()?;
        Ok(Self {
            input_buses,
            samples,
            sources: vec![std::ptr::null_mut(); channels],
            outputs: outputs
                .into_iter()
                .map(|bus| {
                    let list = BufferList::new(bus.channels.len());
                    (bus, list)
                })
                .collect(),
            scratch: scratch
                .map(|bus| {
                    let length = bus
                        .channels
                        .len()
                        .checked_mul(maximum)
                        .ok_or(AuError::ProcessingStorage)?;
                    let mut samples = Vec::new();
                    samples
                        .try_reserve_exact(length)
                        .map_err(|_| AuError::ProcessingStorage)?;
                    samples.resize(length, 0.0);
                    Ok(Scratch {
                        list: BufferList::new(bus.channels.len()),
                        bus,
                        samples,
                        maximum,
                    })
                })
                .transpose()?,
        })
    }
    fn render(
        &mut self,
        render: *mut DynBlock<Render>,
        input: &[&[f32]],
        output: &mut [&mut [f32]],
        frames: usize,
        position: f64,
    ) -> Result<(), AuError> {
        for (samples, source) in self.samples.iter_mut().zip(&mut self.sources) {
            samples.resize(frames, 0.0);
            *source = samples.as_mut_ptr();
        }
        let input_buses = &self.input_buses;
        let sources = &self.sources;
        // This block and its borrowed caller input live through every synchronous render call.
        // Every pull refills writable scratch from immutable input, including repeated pulls
        // after another output has modified its input buffers in place. Like other hosts, it
        // serves the block's input from its start whatever timestamp the unit passes.
        let pull = StackBlock::new(
            move |_flags: NonNull<AudioUnitRenderActionFlags>,
                  _time: NonNull<AudioTimeStamp>,
                  count: AUAudioFrameCount,
                  bus: NSInteger,
                  list: NonNull<AudioBufferList>| {
                let _audit = plughost_core::audit::callback();
                let Some(input_bus) = usize::try_from(bus)
                    .ok()
                    .and_then(|index| input_buses.get(index))
                    .and_then(Option::as_ref)
                else {
                    return kAudioUnitErr_NoConnection;
                };
                if count as usize > frames {
                    return kAudioUnitErr_NoConnection;
                }
                // SAFETY: the unit passes a valid AudioBufferList for the pull.
                let buffers = unsafe { buffers_of(list.as_ptr()) };
                if buffers.len() != input_bus.channels.len()
                    || buffers.iter().any(|buffer| buffer.mNumberChannels != 1)
                {
                    return kAudioUnitErr_NoConnection;
                }
                let bytes = count.saturating_mul(size_of::<f32>() as u32);
                if buffers
                    .iter()
                    .any(|buffer| !buffer.mData.is_null() && buffer.mDataByteSize < bytes)
                {
                    return kAudioUnitErr_NoConnection;
                }
                for (native, buffer) in buffers.iter_mut().enumerate() {
                    let index = input_bus.channels.start + input_bus.portable(native);
                    // SAFETY: count fits this block. Scratch is owned and reserved for the maximum
                    // block; caller input stays immutable through the native call.
                    let source = input[index].as_ptr();
                    if buffer.mData.is_null() {
                        buffer.mData = sources[index].cast();
                    }
                    // SAFETY: `count` fits both the source channel and the buffer, whose size is
                    // checked above.
                    unsafe { std::ptr::copy(source, buffer.mData.cast::<f32>(), count as usize) };
                    buffer.mDataByteSize = bytes;
                }
                0
            },
        );
        // The FFI block type erases the borrow lifetime. AU must only pull synchronously within
        // this render call, just as it must not retain the caller's input/output sample pointers.
        let pull_ptr = if input.is_empty() {
            std::ptr::null_mut()
        } else {
            NonNull::from(&*pull).as_ptr().cast::<DynBlock<PullInput>>()
        };
        for (bus, list) in &mut self.outputs {
            let channels = &mut output[bus.channels.clone()];
            list.point_at(channels, bus.order);
            let result = render_output(render, bus, list, channels, frames, position, pull_ptr);
            // Native may replace the list's pointers or header, including on failure.
            list.clear();
            result?;
        }
        if let Some(scratch) = &mut self.scratch {
            scratch.render(render, frames, position, pull_ptr)?;
        }
        Ok(())
    }
}

impl Scratch {
    fn render(
        &mut self,
        render: *mut DynBlock<Render>,
        frames: usize,
        position: f64,
        pull: *mut DynBlock<PullInput>,
    ) -> Result<(), AuError> {
        let bytes = (frames * size_of::<f32>()) as u32;
        let start = self.samples.as_mut_ptr();
        for (channel, buffer) in self.list.buffers().iter_mut().enumerate() {
            *buffer = AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: bytes,
                // SAFETY: the storage holds `maximum` samples for each of the list's channels.
                mData: unsafe { start.add(channel * self.maximum) }.cast(),
            };
        }
        let result = call(render, &self.bus, &mut self.list, frames, position, pull);

        // Native may replace the list's pointers or header, including on failure.
        self.list.clear();
        result
    }
}
pub(super) fn render(
    prepared: &mut Prepared,
    input: &[&[f32]],
    output: &mut [&mut [f32]],
    frames: usize,
    position: f64,
) -> Result<(), AuError> {
    prepared.buffers.render(
        RcBlock::as_ptr(&prepared.render),
        input,
        output,
        frames,
        position,
    )
}
fn render_output(
    render: *mut DynBlock<Render>,
    bus: &BusBuffer,
    list: &mut BufferList,
    channels: &mut [&mut [f32]],
    frames: usize,
    position: f64,
    pull: *mut DynBlock<PullInput>,
) -> Result<(), AuError> {
    call(render, bus, list, frames, position, pull)?;
    let bytes = frames
        .checked_mul(size_of::<f32>())
        .ok_or(AuError::RenderOutput)?;
    // SAFETY: the list is this bus's own, aligned and initialized.
    if unsafe { (*list.as_mut_ptr()).mNumberBuffers } as usize != channels.len() {
        return Err(AuError::RenderOutput);
    }
    for (native, buffer) in list.buffers().iter().enumerate() {
        let channel = &mut channels[bus.portable(native)];
        if buffer.mNumberChannels != 1
            || (buffer.mDataByteSize as usize) < bytes
            || buffer.mData.is_null()
        {
            return Err(AuError::RenderOutput);
        }
        let rendered = buffer.mData.cast::<f32>();
        if rendered != channel.as_mut_ptr() {
            // SAFETY: the unit's buffer holds `frames` samples, checked above, and so does the
            // channel.
            unsafe { std::ptr::copy(rendered, channel.as_mut_ptr(), frames) };
        }
    }
    Ok(())
}

/// Asks the unit to render `frames` of `bus` at `position` into `list`.
fn call(
    render: *mut DynBlock<Render>,
    bus: &BusBuffer,
    list: &mut BufferList,
    frames: usize,
    position: f64,
    pull: *mut DynBlock<PullInput>,
) -> Result<(), AuError> {
    let mut flags = AudioUnitRenderActionFlags::empty();
    // SAFETY: AudioTimeStamp is plain C data.
    let mut time: AudioTimeStamp = unsafe { std::mem::zeroed() };
    time.mSampleTime = position;
    time.mFlags = AudioTimeStampFlags::SampleTimeValid;
    // SAFETY: `render` is the unit's live render block; every pointer it takes is a local or the
    // list, sized for this bus.
    let status = unsafe {
        let _call = crate::float_mode::PluginCall::enter();
        (*render).call((
            NonNull::from(&mut flags),
            NonNull::from(&mut time),
            frames as AUAudioFrameCount,
            bus.index as NSInteger,
            NonNull::new_unchecked(list.as_mut_ptr()),
            pull,
        ))
    };
    if status != 0 {
        return Err(AuError::Render(status));
    }
    Ok(())
}

#[cfg(test)]
#[path = "render_audio_tests.rs"]
mod tests;
