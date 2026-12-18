use objc2_audio_toolbox::{
    AUAudioUnit, AUAudioUnitV2Bridge, AudioUnitGetPropertyInfo, kAudioUnitProperty_BypassEffect,
    kAudioUnitScope_Global,
};
use plughost_core::{BypassState, PluginKind, Support};

use super::{AuError, Plugin};

/// Whether the unit has a native bypass. A version 2 unit of any kind has one when
/// `kAudioUnitProperty_BypassEffect` is a writable `UInt32`, as instruments and MIDI processors
/// may have too, though `AUBase`'s music device does not. A version 3 unit has no such property
/// to ask: `AUAudioUnit` stores `shouldBypassEffect` whether the unit heeds it or not, so only an
/// effect's bypass is taken as possible.
fn support(unit: &AUAudioUnit, kind: PluginKind) -> Support {
    let Some(bridge) = unit.downcast_ref::<AUAudioUnitV2Bridge>() else {
        return if matches!(
            kind,
            PluginKind::Effect | PluginKind::MidiEffect | PluginKind::MusicEffect
        ) {
            Support::Unknown
        } else {
            Support::Unsupported
        };
    };
    let mut bytes = 0;
    let mut writable = 0;
    // SAFETY: the bridge's AudioUnit lives as long as the bridge, and the outputs are locals.
    let status = unsafe {
        AudioUnitGetPropertyInfo(
            bridge.audioUnit(),
            kAudioUnitProperty_BypassEffect,
            kAudioUnitScope_Global,
            0,
            &mut bytes,
            &mut writable,
        )
    };
    (status == 0 && writable != 0 && bytes == size_of::<u32>() as u32).into()
}

impl Plugin {
    pub(crate) fn bypass(&self) -> Result<BypassState, AuError> {
        let unit = self.shared_unit()?;
        let support = support(&unit, self.info.kind);
        Ok(BypassState::new(
            support,
            // SAFETY: a Retained keeps the unit alive, and the call takes plain values.
            (support != Support::Unsupported).then(|| unsafe { unit.shouldBypassEffect() }),
        ))
    }

    /// Sets native bypass without replacing state or overriding native latency/tail reports.
    pub(crate) fn set_bypass(&mut self, enabled: bool) -> Result<(), AuError> {
        let unit = self.shared_unit()?;
        if support(&unit, self.info.kind) == Support::Unsupported {
            return Err(AuError::BypassUnsupported);
        }
        // SAFETY: a Retained keeps the unit alive, and the call takes plain values.
        unsafe { unit.setShouldBypassEffect(enabled) };
        // SAFETY: a Retained keeps the unit alive, and the call takes plain values.
        if unsafe { unit.shouldBypassEffect() } != enabled {
            return Err(AuError::BypassUnsupported);
        }
        Ok(())
    }
}
