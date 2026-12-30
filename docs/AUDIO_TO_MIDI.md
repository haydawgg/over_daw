# Audio to MIDI

For a dry track, choose **Single instrument**, **Vocals / solo melody** or **Drums**. These modes skip separation. For a mix, select **Full song** and enable only the parts you want. The built-in separator uses overlapping filters and can put the same note on more than one instrument.

## Beatboxing

Choose **Beatboxing (experimental)** and record in one go: four kicks, a pause, four snares, a pause, four hi-hats, a pause, then your beat. Pause for at least a second each time. OverDAW compares every later hit with your own sounds instead of with real drums, cuts the examples away and keeps only the beat. It remembers the sounds, so the next recording can go straight to the beat. Teach it again for another person or microphone.

It names each hit kick, snare or closed hi-hat, one at a time. If two of your sounds are too alike, it says which. So far this is tested on generated sounds only, not measured on real recordings.

## Quality

- **Standard** uses the built-in detector in a default build. Installed versions (except on Intel Macs) and ONNX builds default to **Neural**, with **Fast DSP** available to skip neural inference. Installers include the models, so nothing is downloaded. Splitting a full song into stems still uses the built-in filters there.
- **Cross-check** matches attacks one to one with a second, shifted DSP pass. Agreement on timing and duration influences confidence. It blends velocities, checks piano releases and reduces duplicate notes shared across three or more stems. Use **Next low confidence** to inspect uncertain passages. Strength is a ranking signal. Even many flagged notes can be correct.
- MuScriptor is a separate full-mix mode. It has no isolated instrument audio. Arranged clip transcription uses local DSP.

## Expression in Cross-check

For voice, bass and guitar, the ONNX build downloads [CREPE Tiny](https://huggingface.co/UAI-Software/crepe-onnx) on first use and verifies the model checksum. Audio stays on this computer. The default build uses local autocorrelation, also available if CREPE fails. Pitch samples are 10 ms apart. A consistent octave disagreement can change a lower-confidence isolated vocal or bass note. Check that your instrument uses a two-semitone bend range. Larger slides can exceed this range. The continuous tracker skips overlapping notes because pitch bends affect the entire MIDI channel.

Guitar analysis estimates playable positions on six strings in standard tuning with 24 frets. It softens connected hammer-ons and pull-offs when the recording lacks a new pick attack. Alternate tunings can give misleading confidence scores. Piano analysis infers sustain pedal down and up (CC64) from multiple ringing pitches crossing a new attack. That estimate can mistake held keys for pedaling.

## Correct a phrase

Open **Edit notes**. The source label identifies the isolated stem, source mix or clip. Separated tracks reuse the signal from before playback processing, including when saving stems is off. Two layers split from Other share that band's audio. The review snapshot is temporary. Longer snapshots use private memory-mapped files.

Drag over the waveform to select up to 30 seconds. Turn on **Loop** to repeat the preview, then alternate **Play source** and **Play notes**. The notes preview uses reference tones. **Spectrum** shows relative pitch energy behind the roll. Zoom to the region to see short attacks.

Select a note and use **Lock** to protect it during this edit session. Adjust **Onset** and click **Regenerate region**. Click individual green notes to accept and lock them. **Keep original** dismisses the remaining proposals. **Use detected** replaces unlocked notes starting inside the region. Undo and redo include lock state. **Apply corrections** returns to import review.

**Find missing** lowers the onset threshold and reads an extra 400 ms of context on each side. Review the green suggestions. **Add detected** keeps existing notes. **Clean region** merges almost simultaneous duplicates and weak, short fragments. It can remove weak notes that overlap a locked note at the same pitch. Check fast repeated notes before applying. Undo restores the previous notes, locks and bends.

## Timing

**Keep pickups** disables first-beat trimming for the whole import. Per-instrument quantization moves the strings in a guitar strum together and preserves their spacing. To transfer timing, select notes in the piano roll and choose **Notes > Capture groove**. With no selection, this uses the whole clip. Switch to the destination clip, choose a sixteenth-note grid and press **Q**. The slider scales the median offset for each sixteenth within a bar. The template stays in the editor until cleared or replaced.

## Reproduce the measurements

Run from the repository root.

```sh
cargo test -p daw-transcribe --test transcription_accuracy -- --nocapture
cargo test -p daw-transcribe --lib
cargo test -p daw-ui audio_to_midi
cargo test -p daw-ui captured_groove
python scripts/benchmark-maestro.py --onnx
```

The last command uses network access, downloads Basic Pitch on first use and reads 15 seconds from each of the first three [MAESTRO v3](https://magenta.tensorflow.org/datasets/maestro) test recordings via HTTP ranges. Temporary excerpts are removed after scoring. Omit the flag for DSP. A match requires the correct pitch or drum class within 50 ms. A correct ending is within 50 ms or 20% of the reference duration, whichever is larger.

| Synthetic case | Before | After |
| --- | --- | --- |
| Six piano triads | 18 matched, 7 extra | 18 matched, 0 extra |
| Four strummed chords | 16 of 21 matched, 7 extra | 19 of 21 matched, 4 extra |
| Original drum pattern | F1 0.83 | F1 1.00 |
| Bass and lead scales | 14 of 14 each | 14 of 14 each |

The drum pattern retains the original biased noise signal for comparison. New isolation tests use centered noise at 22.05 and 44.1 kHz. The mixed-song test still produces 12 extra pitched notes for eight reference notes on the DSP separator.

On the three piano excerpts, neural onset F1 was 0.75, 0.83 and 0.88 with either setting. Cross-check raised the shares of matched endings within tolerance from 12%, 20% and 46% to 15%, 23% and 48%. Median duration error worsened on the third excerpt. These short excerpts informed development and cannot establish general accuracy. These scores measure note boundaries. They do not measure pedal accuracy.

### Guitar, voice and ensemble

Run `python scripts/benchmark-performances.py --onnx` to score Standard and Cross-check. Use `--only guitar`, `--only melody` or `--only song` to limit downloads. Omit `--onnx` for DSP. The script downloads temporary excerpts and annotations. Consult each dataset's terms before reuse.

- [GuitarSet](https://zenodo.org/records/3371780) by Xi et al. provides the microphone recordings and string annotations. The first 20 seconds of 03_SS1-100-C#_comp and 04_Jazz2-110-Bb_solo scored 0.76 and 0.77 onset F1 with both neural settings.
- The [Children's Song Dataset](https://zenodo.org/records/4785016) provides sung English performances and syllable-aligned pitch labels. The first 20 seconds of en001a and en007a scored 0.65 and 0.49 with both settings. Adjacent syllables can share a pitch.
- [URMP](https://labsites.rochester.edu/air/projects/URMP.html) by Li et al. supplies the complete Jupiter violin and cello duet via a [pinned mirror](https://huggingface.co/datasets/Eredis02/URMP/tree/58177a0f0f816e621b3d5d304c5fd1a03c035a86/01_Jupiter_vn_vc). The six-stem model has no dedicated violin or cello output. Both neural settings scored 0.39 onset F1. Cross-check recovered 75% of labeled onsets with 27% precision. Extra notes across stems are a significant limitation. Peak working set of the Windows debug test process was about 4.7 GiB across both imports.

### Long recordings

Run `cargo test -p daw-transcribe --test transcription_accuracy long_performance -- --ignored --nocapture`. The test imports a five-minute synthetic performance with 600 notes through DSP Cross-check, verifies file-backed review audio and checks every 30-second boundary for missed or duplicate attacks. All 600 notes matched in the local DSP run. The secondary detector reads 30-second blocks with one second of context on either side. CREPE resamples in ten-second windows. Gain staging reuses the resampled buffer. Full-song neural separation still needs substantial memory and imports are capped at 15 minutes.
