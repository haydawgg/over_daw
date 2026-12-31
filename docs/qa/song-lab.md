# Trying Song Lab

Run `cargo run -p daw-ui` on this branch, open a copy of a project and choose **View → Song Lab · Prototype**. Keep the floating window open while changing selections. Escape closes it. Only applied edits are saved. Use Undo after each comparison.

## First pass · rewrite a chorus

1. Open **Chords**. Pick a start bar, four roots and major or minor quality. **Print bass + keys** creates two instrument tracks with one regular MIDI clip per bar. Loop those bars.
2. Change one root and press **Update unlocked bars**. Check that both parts change and that the track count stays the same.
3. Edit a bass pickup in the piano roll. Change that bar's chord. An update should refuse to overwrite your playing and leave the other part intact. Lock the bar to keep both parts and update other bars. Save and reopen.
4. Choose **Detach both parts** to keep the MIDI and clear the lane. Undo should bring the lane back. The prototype keeps one four-bar lane per song. It uses root pulses and triads with explicit updates. It does not infer chords or generate stylistic performances.

## Second pass · edit a beat

| Area | Try it | Check |
| --- | --- | --- |
| Phrases | Select a MIDI phrase or step pattern and **Place linked** in a free bar. The same control is in Pattern Desk → Playlist. | Add a note in either clip. Both should sound the change after reopening. **Make unique** isolates a fill. **Place Copy** still creates an independent placement. |
| Sounds | Filter the 19 existing instrument roles. Add a patch track or loop a synth part and swap its sound. | New tracks get the role's effects. Swapping changes the instrument and filter while keeping the existing inserts. A hosted instrument blocks replacement. Use Undo for A/B. |
| Rhythm | Select a plain MIDI bass clip and choose a drum clip as the guide. Try kicks only and 50% strength. | Review the count before applying. Only starts close to a guide attack move. Durations, pitches and velocities stay intact. Check repeated placements too. |

Links cover same-track clips with up to 4,096 notes, 16 placements per group and 16 groups. Takes, controllers and trimmed sources are excluded. Position, mute and color stay local. Deleting a member, changing clip shape or editing multiple members together can dissolve a group. Rhythm uses clip-relative timing, repeats the guide cycle and leaves attacks farther than a sixteenth alone. Check for doubled attacks after moving tightly spaced notes.

## Third pass · recording

- **Comps** saves named choices across multi-take audio stacks on one ungrouped track. Save A, swipe another lane through the middle, save B, reopen and recall both. The earlier version should still work across the new cuts. Names refer to take lanes. They do not back up files, fades or processing. Test on unwarped, non-looping takes.
- **Tempo** works on a single plain recording starting at bar 1, with no existing MIDI, frozen tracks, tempo events or meter changes. Use a quarter-note meter. Stop playback, review the estimated BPM and drift points, then set project tempo. Check that the recording duration stays constant and listen with the metronome. The detector measures phase and shifts change points accordingly. It leaves the first attack in place, so trim lead-in first for a downbeat on bar 1. Short recordings may yield only one BPM.
- **Pitch** works best on an isolated, sustained voice. Detect notes, select one by time and pitch, adjust centering and optionally shift by up to two semitones. Apply and compare the boundaries with Undo. The tuner estimates median pitch over a stable region. OverDAW splits the clip and uses its spectral shift on the middle slice. Listen for consonant, vibrato, formant and split artifacts. This first pass handles a single correction per scan.

Both scans use decoded project audio up to 90 seconds, without network access. Use an unfrozen, ungrouped clip without loops, takes, warp pins, pitch shifts or Follow Tempo. Consolidate a separate copy if needed. Changing the source or tempo invalidates the result.

## Engineering checks

- `cargo test -p daw-ui --lib song_lab` exercises selection, editing, persistence, undo, synthetic audio and View-menu interaction.
- `cargo test -p daw-core --lib` checks the shared model and edit funnel.
- Optional `song_lab` metadata stores group membership, player references and comp choices. Empty metadata is omitted. Earlier builds can discard the metadata on save. Keep the test copy separate.
- Test real microphones, long sessions, other platforms and listening quality before release. The existing output warnings and stem-return defaults are separate issues outside this prototype.
