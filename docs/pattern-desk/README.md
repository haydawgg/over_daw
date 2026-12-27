# Pattern Desk

An alternative native workspace for writing a beat, turning it into a phrase and placing it in a song. It opens the **same** OverDAW project: the channel bank, rack and playlist are views over real clips. The classic workspace stays the default. No conversion or migration is required.

**Open:** View → Pattern Desk, or `cargo run --locked -p daw-ui --bin daw-ui -- --pattern-desk`. **Leave:** Classic view, at the end of the desk's toolbar. The menus, Undo, Export and transport stay where they are in the classic workspace. File → Open Demo supplies a populated song; select **+ Drum channel** to add a kit and a step clip, or use any project with MIDI or step clips.

1. **Rack** (Alt+1): select a channel and clip in Project Bank. Tap a cell to add/remove a hit; Shift+click toggles the accent and preserves velocity, probability and ratchets of existing hits. Below the grid, the velocity lane shows one voice's velocities on the visible page: click a voice name (or any of its steps) to choose it, then drag across the bars to draw a contour. Steps you cross become hits, and one drag is one Undo. Numbered pages expose all 16–64 steps on small screens. Chain slots use the variations in the song. **Play song from here** plays the whole song from this clip, without silently soloing it or changing a routing/loop.
2. **Playlist** (Alt+2): a bar is a real meter-map bar. Click an occupied cell to select its clip. On the source channel click an empty bar or use the numbered bar header, then **Place copy**. This is an independent MIDI/step phrase, not a linked FL pattern. The entire destination must be free of MIDI *and* audio, including clips that start partway through the span. No changes until you press Place. Undo removes that copy. Audio blocks remain selectable for editing in the native editor.
3. **Clip editor** (Alt+3) opens the selected clip's existing step, piano-roll or audio editor; there is no silent conversion of a pattern to editable notes. **Mixer** (Alt+4) takes you to the full native faders, sends, devices and automation. **Sounds** opens the real instrument/sample browser. Custom keyboard bindings take precedence. Recording/finish-take UI stays available and locks pattern edits and placement until safe.

Use **Channels** on narrow windows to expand the project bank. A single source channel keeps a stamped beat on its own instrument. The workspace is deliberately session-only; songs, preferences and file format need no extra workspace state.

## From a beat to an arrangement

Start with a one-bar step pattern. **Loop Pattern** plays its exact span with all tracks in the mix. Choosing a new clip leaves that range alone. Press **Loop Pattern** on the new clip to move it, or press it on the playing range to disable looping without stopping playback. Gold outlines mark the loop in Playlist.

In **Playlist**, select bar 5 on the same channel and choose **Make Variation** (Alt+V). The copy opens in Rack for step patterns or the piano roll for MIDI. The original keeps its name and notes. Without an explicit target, the copy starts on the first bar boundary at or after the source end. If that location is busy, choose a free bar. The command is also in the Clip menu, command search and the pattern's right-click menu. Undo an edit to restore the copy, then Undo again to remove it.

Return to Playlist and select the original. **Paint** across bars 2–4 to fill them. Select the variation and paint bars 6–8. The first placement starts on a bar line and each repetition uses the actual phrase length. **Select** lets you drag a clip from the bank or playlist onto a free bar on its channel. **Erase** removes whole MIDI clips touched by the stroke. Audio blocks prevent placement and erasure. Watch the range preview before releasing. Escape cancels a drag. Each stroke is one Undo, with a limit of 64 copies and 1,024 new clips per gesture. The numbered bar buttons and **Place copy** remain available from the keyboard.

**EDITING** shows the bar, track and clip. **ARMED** names the next recording destination, or **Nothing armed** appears. Open the multi-track label for the complete list. **RECORDING TO** follows the active take even if arming changes.

In **Sounds → Inst → Presets**, search by instrument or preset, star individual sounds and return to recent loads. Click a row or use the arrow keys in the browser. Turn off **Auto preview** for silent selection and use ▶ to audition manually. Escape stops the preview. **Replace** and **+ Track** are explicit, undoable actions. Favorites, recent loads and automatic preview are saved in your app preferences.

## Verification

- `cargo test -p daw-ui pattern_desk` exercises edit→place→undo→reopen, stale note protection, time signatures and occupied spans, capture guards, the full native window at 1280 and 600 logical points, and keyboard navigation. A virtual engine test seeks to a real phrase and verifies finite non-silent samples on both stereo channels.
- The PR's **Pattern Desk preview** workflow builds the native desktop and plug-in host and uploads matched Classic / Rack / Playlist frames, a compact high-DPI pair, a Mixer frame and a silent walkthrough of actual widget input. The gallery runs on software graphics and a clocked 48 kHz virtual JACK output, not a physical interface. The PNGs and MP4 are review artifacts rather than production assets. No FL Studio artwork, fonts or resources are used.
