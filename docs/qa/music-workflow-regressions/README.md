# MIDI export: keep the empty bars

These are two actual exports of the same synthetic OverDAW arrangement: 4/4, 120 BPM, three four-bar MIDI clips. The kick plays once in bar one, the chord twice in bar two, and the reference five times with its final note ending at bar five. No audio assets or external instruments are required.

| On importing the file | Kick phrase | Chord answer | Pulse reference |
| --- | ---: | ---: | ---: |
| [Original export](before.mid) | 1 bar | 2 bars | 4 bars |
| [Fixed export](after.mid) | 4 bars | 4 bars | 4 bars |

To compare, drop one MIDI file into a blank OverDAW arrangement, then do the same with the other in a new project. To reproduce the export, create the three four-bar clips described above, export MIDI, and import the resulting file into a fresh project. The fix is in the exporter, so you can open the two supplied MIDI files in **the same build** and see the difference.

![Native arrangement before and after importing the two files](midi-import-comparison.jpg)

[Watch the matched native recordings](midi-import-comparison.mp4). Both runs used OverDAW's real MIDI exporter and a native Linux desktop on a virtual display. A test input adapter delivered the same file drop on frame 14 through the normal import path. The image and video crop the same arrangement area; the application content was not redrawn. The old MIDI file track endpoints were 240, 5,040 and 15,360 ticks; after the fix all three end at 15,360 ticks. The note events are unchanged. There is no physical-device or listening-test claim.
