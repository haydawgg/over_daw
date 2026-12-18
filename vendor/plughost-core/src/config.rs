use crate::errors::InputError;
/// Channel layout of an audio bus. Each layout has one channel order, listed on its variant.
/// Formats whose native order differs are mapped explicitly; a layout a format cannot express
/// is refused rather than approximated.
///
/// Ls and Rs are the surrounds of layouts without side channels. Layouts that also have side
/// surrounds (Lss, Rss) list Ls and Rs as the rear surrounds before them. Height channels are
/// top front (Ltf, Rtf), top middle (Ltm, Rtm) and top rear (Ltr, Rtr); Lw and Rw are the wides.
/// A new variant also belongs in [`Layout::ALL`], which formats search to recognize layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Layout {
    /// No bus, for example the input of an instrument.
    None,
    /// One center channel.
    Mono,
    /// Left, right.
    Stereo,
    /// L R C LFE Ls Rs
    Surround51,
    /// L R C LFE Ls Rs Lss Rss (7.1 surround with side channels)
    Surround71,
    /// L R C
    Lcr,
    /// L R Ls Rs
    Quad,
    /// L R C Ls Rs
    Surround50,
    /// L R C Ls Rs Lss Rss
    Surround70,
    /// L R C LFE Ls Rs Ltm Rtm
    Surround512,
    /// L R C LFE Ls Rs Ltf Rtf Ltr Rtr
    Surround514,
    /// L R C LFE Ls Rs Lss Rss Ltm Rtm
    Surround712,
    /// L R C LFE Ls Rs Lss Rss Ltf Rtf Ltr Rtr
    Surround714,
    /// L R C LFE Ls Rs Lss Rss Ltf Rtf Ltr Rtr Ltm Rtm Lw Rw
    Surround916,
    /// First-order ambisonics: ACN channel order, SN3D normalization.
    Ambisonics1,
    /// Second-order ambisonics: ACN channel order, SN3D normalization.
    Ambisonics2,
    /// Third-order ambisonics: ACN channel order, SN3D normalization.
    Ambisonics3,
    /// Fourth-order ambisonics: ACN channel order, SN3D normalization.
    Ambisonics4,
}

impl Layout {
    /// Every layout, in declaration order.
    pub const ALL: [Layout; 18] = [
        Layout::None,
        Layout::Mono,
        Layout::Stereo,
        Layout::Surround51,
        Layout::Surround71,
        Layout::Lcr,
        Layout::Quad,
        Layout::Surround50,
        Layout::Surround70,
        Layout::Surround512,
        Layout::Surround514,
        Layout::Surround712,
        Layout::Surround714,
        Layout::Surround916,
        Layout::Ambisonics1,
        Layout::Ambisonics2,
        Layout::Ambisonics3,
        Layout::Ambisonics4,
    ];

    /// Number of planar channels in this layout.
    pub const fn channels(self) -> usize {
        match self {
            Layout::None => 0,
            Layout::Mono => 1,
            Layout::Stereo => 2,
            Layout::Lcr => 3,
            Layout::Quad | Layout::Ambisonics1 => 4,
            Layout::Surround50 => 5,
            Layout::Surround51 => 6,
            Layout::Surround70 => 7,
            Layout::Surround71 | Layout::Surround512 => 8,
            Layout::Ambisonics2 => 9,
            Layout::Surround514 | Layout::Surround712 => 10,
            Layout::Surround714 => 12,
            Layout::Surround916 | Layout::Ambisonics3 => 16,
            Layout::Ambisonics4 => 25,
        }
    }

    /// The layout's name: its variant's name in lowercase, such as `mono`, `stereo` or
    /// `surround51`. [`Layout::from_name`] reads it back; it does not change between releases.
    pub const fn name(self) -> &'static str {
        match self {
            Layout::None => "none",
            Layout::Mono => "mono",
            Layout::Stereo => "stereo",
            Layout::Surround51 => "surround51",
            Layout::Surround71 => "surround71",
            Layout::Lcr => "lcr",
            Layout::Quad => "quad",
            Layout::Surround50 => "surround50",
            Layout::Surround70 => "surround70",
            Layout::Surround512 => "surround512",
            Layout::Surround514 => "surround514",
            Layout::Surround712 => "surround712",
            Layout::Surround714 => "surround714",
            Layout::Surround916 => "surround916",
            Layout::Ambisonics1 => "ambisonics1",
            Layout::Ambisonics2 => "ambisonics2",
            Layout::Ambisonics3 => "ambisonics3",
            Layout::Ambisonics4 => "ambisonics4",
        }
    }

    /// The layout named `name`, as [`Layout::name`] gives it; `None` for any other text.
    pub fn from_name(name: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|layout| layout.name() == name)
    }

    /// The first layout of [`Layout::ALL`] with `channels` channels, for audio that says nothing
    /// else of its channels: mono for one, stereo for two, [`Layout::Surround51`] for six, and
    /// for eight [`Layout::Surround71`] rather than [`Layout::Surround512`]. `None` for zero and
    /// for counts no layout has.
    pub fn for_channels(channels: usize) -> Option<Layout> {
        Layout::ALL
            .into_iter()
            .find(|layout| *layout != Layout::None && layout.channels() == channels)
    }
}

impl std::fmt::Display for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The main bus layouts of a chain: what its first slot takes and what each slot gives, in slot
/// order, as `Chain::main_bus_config` takes them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ChainLayout {
    /// What the first slot takes.
    pub input: Layout,
    /// What each slot gives, one per slot.
    pub outputs: Vec<Layout>,
}

impl ChainLayout {
    /// `slots` slots that each take and give `layout`.
    pub fn uniform(layout: Layout, slots: usize) -> ChainLayout {
        ChainLayout {
            input: layout,
            outputs: vec![layout; slots],
        }
    }

    /// `slots` slots in `input` up to the slot `from`, which takes `input` and gives `output`;
    /// every slot after it takes and gives `output`. The number of slots comes before the index
    /// of the slot that changes. For example a mono chain whose slot `from` turns mono into
    /// stereo. A `from` past the last slot leaves the whole chain in `input`.
    pub fn widened(input: Layout, slots: usize, from: usize, output: Layout) -> ChainLayout {
        ChainLayout {
            input,
            outputs: (0..slots)
                .map(|slot| if slot >= from { output } else { input })
                .collect(),
        }
    }

    /// What slot `slot` takes: the chain's input for the first, otherwise what the slot before
    /// gives. `None` past the last slot.
    pub fn input_of(&self, slot: usize) -> Option<Layout> {
        if slot >= self.outputs.len() {
            return None;
        }
        Some(match slot {
            0 => self.input,
            _ => self.outputs[slot - 1],
        })
    }
}

/// Floating-point precision of the prepared audio buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SampleFormat {
    /// IEEE 754 single-precision samples.
    F32,
    /// IEEE 754 double-precision samples.
    F64,
}

/// The processing mode reported to the plugin. Offline rendering is not paced to wall-clock time;
/// `Realtime` only changes what the plugin is told, for plugins that misbehave in offline mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProcessMode {
    /// Tell the plugin it may use its offline rendering mode. This is the default.
    #[default]
    Offline,
    /// Tell the plugin it is processing in real time; this does not provide real-time scheduling.
    Realtime,
}

/// Processing configuration for a plugin’s main input and output buses.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ProcessConfig {
    /// Samples per second; must be finite and greater than zero.
    pub sample_rate: f64,
    /// Maximum frames per processing call, from 1 through `i32::MAX`.
    pub max_block_size: usize,
    /// Sample precision used by every channel.
    pub sample_format: SampleFormat,
    /// Requested main input bus layout; `None` for an instrument without input.
    pub input: Layout,
    /// Requested main output bus layout.
    pub output: Layout,
    /// Processing mode reported to the plugin.
    pub mode: ProcessMode,
}

impl ProcessConfig {
    /// Offline processing of `input` to `output`; see [`Self::with_mode`].
    #[must_use]
    pub const fn new(
        sample_rate: f64,
        max_block_size: usize,
        sample_format: SampleFormat,
        input: Layout,
        output: Layout,
    ) -> ProcessConfig {
        ProcessConfig {
            sample_rate,
            max_block_size,
            sample_format,
            input,
            output,
            mode: ProcessMode::Offline,
        }
    }

    /// Reports `mode` to the plugin.
    #[must_use]
    pub const fn with_mode(mut self, mode: ProcessMode) -> ProcessConfig {
        self.mode = mode;
        self
    }

    /// Validates scalar values before a format changes the current processing setup.
    /// Layout and sample-format support are negotiated with the plugin afterwards.
    ///
    /// # Errors
    ///
    /// Fails with [`InputError::SampleRate`] for a sample rate that is not finite and positive,
    /// and [`InputError::BlockSize`] for a block size of zero or over `i32::MAX`.
    pub fn validate(&self) -> Result<(), InputError> {
        validate_processing(self.sample_rate, self.max_block_size)
    }
}

pub(crate) fn validate_processing(
    sample_rate: f64,
    max_block_size: usize,
) -> Result<(), InputError> {
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(InputError::SampleRate);
    }
    // VST3 uses signed 32-bit block lengths; CLAP and AU use unsigned 32-bit lengths.
    if max_block_size == 0 || max_block_size > i32::MAX as usize {
        return Err(InputError::BlockSize);
    }
    Ok(())
}
