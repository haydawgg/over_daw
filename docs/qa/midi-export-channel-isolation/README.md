# MIDI export: keys’ sustain pedal leaks onto a separate pluck

At 120 BPM, the automatic pluck plays C5 from 0.50 to 0.75 seconds. Another track explicitly uses MIDI channel 2 and holds CC64 from 0.00 to 2.00 seconds. The test saves and reopens the project before writing each Standard MIDI File.

- [Original export](before.mid): the automatic pluck also gets channel 2. It rings through the release.
- [Corrected export](after.mid): the pluck uses channel 3. Its attack stays the same, and it releases independently.
- [Listen to the two exports](before-after.flac): before at 0:00, after at 0:03.50. Listen to the tail of the second note in each half. This is an offline software-synth comparison, not a recording of a physical device.

Only two of the 156 file bytes differ: the channels of the pluck’s note-on and note-off. A single software receiver (FluidSynth, TimGM6mb.sf2, 44.1 kHz stereo, reverb and chorus off) rendered each actual file. The attacks matched sample-for-sample over 0.55–0.70 s; between 1.10 and 1.80 s, the level fell from −51.43 to −89.18 dBFS RMS. Measurements use the original stereo floats; the listening clip is mono at 22.05 kHz.

To run the on-disk project/export/re-import regression and routing edge cases:

```sh
cargo test -p daw-core --test midi_export_channels
```
