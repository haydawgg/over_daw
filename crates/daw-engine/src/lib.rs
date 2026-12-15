//! Real-time audio engine, polyphonic synthesizer, sample-accurate sequencer,
//! DSP effects, pure-Rust audio file decoding, CLAP plugin hosting, offline WAV
//! exporter, live MIDI input, and CPAL audio output host.

// On targets without the out-of-process plug-in bridge, the instance enums
// collapse to their local variant. The platform-gated matches are still the
// clearest shared form for both configurations.
#![cfg_attr(not(plugin_bridge), allow(clippy::infallible_destructuring_match))]

pub mod audio_edit;
pub mod audio_file;
pub mod audio_input;
pub mod audio_to_midi;
pub mod calibration;
pub mod child_host;
pub mod clap_host;
pub mod export;
pub mod ext_tools;
pub mod fft;
pub mod fx;
pub mod graph;
pub mod host;
pub mod loudness;
pub mod metronome;
pub mod midi_in;
pub mod midi_out;
pub mod note_fx;
pub mod plugin_isolation;
pub mod routing_plan;
pub mod sample_refs;
pub mod sequencer;
pub mod synth;
mod tempo_clip;

pub use audio_edit::{
    AudioEdit, AudioEditError, MAX_CLIP_FRAMES, detect_transients, process_audio_window,
};
pub use audio_file::{
    AudioBufferCache, AudioDecodeError, MissingMedia, decode_audio_bytes, decode_audio_file,
};
pub use audio_input::{
    AudioInput, InputChannelMap, MAX_CAPTURE_CHANNELS, MonitorFeed, demux_interleaved,
    recording_to_decoded, write_audio_buffer_wav, write_recording_wav,
    write_recording_wav_with_overwrite,
};
pub use audio_to_midi::ingest::{
    decode_local_file, prepare_for_separation, prepare_for_transcription,
};
pub use audio_to_midi::{
    AudioBuffer as AudioToMidiBuffer, AudioSource, AudioToMidiError, ExtractedDrumKit,
    ImportOptions, ImportResult, InstrumentChoice, InstrumentRole, KeyEstimate, PipelineConfig,
    PipelineProgress, SeparatorBackend, StemKind as AudioToMidiStemKind, StemProfile,
    TranscriptionConfig, TranscriptionMode, adopt_import_media, apply_import_result,
    apply_import_result_with_options, ensure_default_soundfont, find_available_soundfont,
    import_needs_media, import_track_count, spawn_pipeline,
};
pub use clap_host::{
    ClapAudioNode, ClapHostError, ClapParamInfo, ClapPluginRack, DiscoveredClapPlugin,
    OverDawClapHost, default_clap_search_paths, scan_clap_plugins,
};
pub use export::{
    ExportConfig, ExportError, ExportFormat, ExportMetadata, ExportOptions, ExportRange,
    ExportSummary, WavFormat, export_project_to_audio, export_project_to_wav,
    export_project_to_wav_with_options, export_tracks_to_audio, export_tracks_to_wav,
};
pub use ext_tools::ffmpeg_available;
pub use fx::StereoSvfFilter;
pub use graph::{AudioEngine, DelayGrowRequest, EngineChannels, MAX_BLOCK_FRAMES, grow_delay_line};
pub use host::{
    AudioHost, AudioHostError, AudioHostInfo, AudioOutputOptions, DeviceCapabilities, HostId,
    OutputDeviceInfo, STANDARD_SAMPLE_RATES, clamp_buffer_size, list_available_hosts,
    list_input_devices, list_output_devices, query_output_capabilities,
};
pub use midi_in::{
    MidiInputError, MultiMidiInputHost, TimedMidiEvent, list_midi_input_ports, parse_midi_bytes,
    parse_midi_bytes_with_channel,
};
pub use midi_out::{MidiOutputError, MidiOutputHost, list_midi_output_ports};
pub use sequencer::{AudioRenderContext, NoteSink, Sequencer};
pub use synth::{MAX_VOICES, NoteSource, Synth};
pub use tempo_clip::TempoClipRender;
