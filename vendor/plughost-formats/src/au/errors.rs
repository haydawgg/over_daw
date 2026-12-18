use std::fmt;

use plughost_core::{FailureKind, InputError, Layout, SampleFormat};

use crate::errors::{
    CLOSED, INPUT, NOT_PREPARED, PARAMETER_CONVERSION, PARAMETER_RESULT, STATE_PURPOSE_UNSUPPORTED,
    state_too_large,
};
use plughost_core::messages::{STATE_MISMATCH, UNCONVERTIBLE_OUTPUT_EVENTS, UNKNOWN_EVENT_PORT};

const AUDIO_BUS_METADATA: &str = "the Audio Unit returned invalid audio bus metadata";
const AUDIO_CONFIGURATION: &str = "the Audio Unit does not support the requested bus configuration";
const BYPASS_UNSUPPORTED: &str = "the Audio Unit does not support the requested bypass state";
const FACTORY_PRESET: &str = "the Audio Unit factory preset is unavailable";
const FACTORY_PRESET_METADATA: &str =
    "the Audio Unit returned invalid or excessive factory preset metadata";
const FACTORY_PRESET_SELECTION: &str = "the Audio Unit did not select the requested factory preset";
const CLASS_ID: &str = "not an Audio Unit class ID (24 hexadecimal digits)";
const CLASS_NOT_FOUND: &str = "no registered Audio Unit has class ID";
const BUNDLE: &str = "the Audio Unit bundle could not be read or loaded";
const BUNDLE_CLASS: &str = "the Audio Unit bundle lists no unit with class ID";
const FACTORY: &str = "the Audio Unit bundle does not have the factory function it names";
const INSTANTIATE: &str = "the Audio Unit could not be instantiated";
const SET_PARAMETER: &str = "the Audio Unit rejected the parameter change";
const SAMPLE_FORMAT_UNSUPPORTED: &str = "Audio Units process 32-bit float samples only";
const NO_BUS: &str = "the Audio Unit has no bus for the requested layout";
const LAYOUT_REFUSED: &str = "the Audio Unit refused the requested layout";
const RATE_REFUSED: &str = "the Audio Unit refused the sample rate on an inactive bus";
const ALLOCATE: &str = "the Audio Unit could not allocate render resources";
const MAXIMUM_FRAMES: &str = "the Audio Unit lowered the maximum block size";
const PROCESSING_STORAGE: &str = "could not reserve the prepared Audio Unit audio buffers";
const RENDER: &str = "the Audio Unit's render call failed";
const RENDER_OUTPUT: &str = "the Audio Unit returned render buffers that do not match the request";
const RENDER_BLOCKS: &str = "the Audio Unit returned no render or parameter scheduling block";
const STATE: &str = "the Audio Unit state could not be encoded or decoded";
const STATE_REFUSED: &str = "the Audio Unit refused the state";
const INVALIDATED: &str =
    "the Audio Unit extension connection was invalidated; create a new instance";
const NO_EDITOR: &str = "the Audio Unit has no editor view";

pub(crate) fn unconvertible_output_events(count: u64) -> String {
    format!("{UNCONVERTIBLE_OUTPUT_EVENTS} {count}")
}

/// The code and localized description of an `NSError` returned by an Audio Unit call. The code
/// is an `OSStatus` for Audio Unit errors.
#[derive(Debug)]
pub(crate) struct NativeError {
    pub(crate) code: isize,
    pub(crate) description: String,
}

impl fmt::Display for NativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.description, self.code)
    }
}

impl std::error::Error for NativeError {}

/// Audio Unit loading, configuration, rendering, state, and editor failures.
#[derive(Debug)]
pub(crate) enum AuError {
    Input(InputError),
    UnknownEventPort {
        /// Requested native event port ID.
        id: u64,
    },
    AudioBusMetadata,
    AudioConfiguration,
    BypassUnsupported,
    StateTooLarge,
    FactoryPreset,
    FactoryPresetMetadata,
    FactoryPresetSelection,
    StatePurposeUnsupported,
    ParameterConversion,
    ParameterResult,
    ClassId(String),
    ClassNotFound(String),
    Bundle(std::path::PathBuf),
    BundleClass(String),
    Factory(String),
    Instantiate(Option<NativeError>),
    SampleFormatUnsupported(SampleFormat),
    NoBus(Layout),
    LayoutRefused(Layout, NativeError),
    RateRefused(NativeError),
    Allocate(NativeError),
    MaximumFrames {
        /// The prepared maximum block size.
        requested: usize,
        /// The maximum the unit kept.
        accepted: u64,
    },
    SetParameter(i32),
    NotPrepared,
    ProcessingStorage,
    Render(i32),
    RenderOutput,
    RenderBlocks,
    State,
    /// A version 2 unit refused the state with this `OSStatus`.
    StateRefused(i32),
    StateMismatch,
    Closed,
    Invalidated,
    NoEditor,
}

impl fmt::Display for AuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuError::AudioBusMetadata => f.write_str(AUDIO_BUS_METADATA),
            AuError::AudioConfiguration => f.write_str(AUDIO_CONFIGURATION),
            AuError::BypassUnsupported => f.write_str(BYPASS_UNSUPPORTED),
            AuError::StateTooLarge => state_too_large(f),
            AuError::FactoryPreset => f.write_str(FACTORY_PRESET),
            AuError::FactoryPresetMetadata => f.write_str(FACTORY_PRESET_METADATA),
            AuError::FactoryPresetSelection => f.write_str(FACTORY_PRESET_SELECTION),
            AuError::ParameterConversion => f.write_str(PARAMETER_CONVERSION),
            AuError::ParameterResult => f.write_str(PARAMETER_RESULT),
            AuError::StatePurposeUnsupported => f.write_str(STATE_PURPOSE_UNSUPPORTED),
            AuError::Input(_) => f.write_str(INPUT),
            AuError::ClassId(id) => write!(f, "{CLASS_ID}: {id}"),
            AuError::ClassNotFound(id) => write!(f, "{CLASS_NOT_FOUND} {id}"),
            AuError::Bundle(path) => write!(f, "{BUNDLE}: {}", path.display()),
            AuError::BundleClass(id) => write!(f, "{BUNDLE_CLASS} {id}"),
            AuError::Factory(name) => write!(f, "{FACTORY}: {name}"),
            AuError::Instantiate(_) => f.write_str(INSTANTIATE),
            AuError::SetParameter(status) => write!(f, "{SET_PARAMETER} (OSStatus {status})"),
            AuError::SampleFormatUnsupported(format) => {
                write!(f, "{SAMPLE_FORMAT_UNSUPPORTED} ({format:?})")
            }
            AuError::NoBus(layout) => write!(f, "{NO_BUS} ({layout:?})"),
            AuError::LayoutRefused(layout, _) => write!(f, "{LAYOUT_REFUSED} ({layout:?})"),
            AuError::RateRefused(_) => f.write_str(RATE_REFUSED),
            AuError::Allocate(_) => f.write_str(ALLOCATE),
            AuError::MaximumFrames {
                requested,
                accepted,
            } => write!(f, "{MAXIMUM_FRAMES} from {requested} to {accepted} frames"),
            AuError::NotPrepared => f.write_str(NOT_PREPARED),
            AuError::Invalidated => f.write_str(INVALIDATED),
            AuError::ProcessingStorage => f.write_str(PROCESSING_STORAGE),
            AuError::UnknownEventPort { id } => write!(f, "{UNKNOWN_EVENT_PORT} ({id})"),
            AuError::Render(status) => write!(f, "{RENDER} (OSStatus {status})"),
            AuError::RenderOutput => f.write_str(RENDER_OUTPUT),
            AuError::RenderBlocks => f.write_str(RENDER_BLOCKS),
            AuError::State => f.write_str(STATE),
            AuError::StateRefused(status) => write!(f, "{STATE_REFUSED} (OSStatus {status})"),
            AuError::StateMismatch => f.write_str(STATE_MISMATCH),
            AuError::Closed => f.write_str(CLOSED),
            AuError::NoEditor => f.write_str(NO_EDITOR),
        }
    }
}

impl std::error::Error for AuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Input(error) => Some(error),
            Self::Instantiate(Some(error))
            | Self::LayoutRefused(_, error)
            | Self::RateRefused(error)
            | Self::Allocate(error) => Some(error),
            _ => None,
        }
    }
}

impl AuError {
    /// The `OSStatus` of the failed call, or the code of the `NSError` it returned.
    pub(crate) fn native_code(&self) -> Option<i32> {
        match self {
            Self::Render(status) | Self::SetParameter(status) | Self::StateRefused(status) => {
                Some(*status)
            }
            Self::Instantiate(Some(error))
            | Self::LayoutRefused(_, error)
            | Self::RateRefused(error)
            | Self::Allocate(error) => i32::try_from(error.code).ok(),
            _ => None,
        }
    }

    /// Classifies this failure for scan policy and helper diagnostics.
    pub(crate) fn kind(&self) -> FailureKind {
        match self {
            Self::AudioBusMetadata | Self::RenderBlocks => FailureKind::Host,
            Self::AudioConfiguration | Self::ProcessingStorage => FailureKind::Configuration,
            Self::BypassUnsupported => FailureKind::Unsupported,
            Self::StateTooLarge => FailureKind::State,
            Self::FactoryPreset => FailureKind::InvalidInput,
            Self::FactoryPresetMetadata => FailureKind::Host,
            Self::FactoryPresetSelection => FailureKind::State,
            Self::StatePurposeUnsupported => FailureKind::Unsupported,
            Self::ParameterConversion => FailureKind::Unsupported,
            Self::ParameterResult => FailureKind::Host,
            Self::Input(_) | Self::ClassId(_) | Self::UnknownEventPort { .. } => {
                FailureKind::InvalidInput
            }
            Self::ClassNotFound(_) | Self::BundleClass(_) => FailureKind::NotFound,
            Self::Instantiate(_) | Self::Bundle(_) | Self::Factory(_) => FailureKind::Load,
            Self::SetParameter(_) => FailureKind::State,
            Self::SampleFormatUnsupported(_) | Self::NoEditor => FailureKind::Unsupported,
            Self::NoBus(_)
            | Self::LayoutRefused(_, _)
            | Self::RateRefused(_)
            | Self::Allocate(_)
            | Self::MaximumFrames { .. } => FailureKind::Configuration,
            Self::NotPrepared => FailureKind::NotPrepared,
            Self::Closed => FailureKind::Closed,
            Self::Invalidated => FailureKind::RestartRequired,
            Self::StateMismatch => FailureKind::StateMismatch,
            Self::State | Self::StateRefused(_) => FailureKind::State,
            Self::Render(_) | Self::RenderOutput => FailureKind::Processing,
        }
    }
}
