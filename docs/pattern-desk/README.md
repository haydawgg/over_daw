# Pattern Desk

An alternative native workspace for writing a beat, turning it into a phrase and placing it in a song. It opens the **same** OverDAW project: the channel bank, rack and playlist are views over real clips. The classic workspace stays the default. No conversion or migration is required.

**Open:** View → Pattern Desk, or `cargo run --locked -p daw-ui --bin daw-ui -- --pattern-desk`. **Leave:** Classic view (top right). File → Open Demo supplies a populated song; select **+ Drum channel** to add a kit and a step clip, or use any project with MIDI or step clips.

1. **Rack** (Alt+1): select a channel and clip in Project Bank. Tap a cell to add/remove a hit; Shift+click toggles the accent and preserves velocity, probability and ratchets of existing hits. Below the grid, the velocity lane shows one voice's velocities on the visible page: click a voice name (or any of its steps) to choose it, then drag across the bars to draw a contour. Steps you cross become hits, and one drag is one Undo. Numbered pages expose all 16–64 steps on small screens. Chain slots use the variations in the song. **Play from clip** plays the whole song from this clip, without silently soloing it or changing a routing/loop.
2. **Playlist** (Alt+2): a bar is a real meter-map bar. Click an occupied cell to select its clip. On the source channel click an empty bar or use the numbered bar header, then **Place copy**. This is an independent MIDI/step phrase, not a linked FL pattern. The entire destination must be free of MIDI *and* audio, including clips that start partway through the span. No changes until you press Place. Undo removes that copy. Audio blocks are selectable, not stampable.
3. **Clip editor** (Alt+3) opens the selected clip's existing step, piano-roll or audio editor; there is no silent conversion of a pattern to editable notes. **Mixer** (Alt+4) takes you to the full native faders, sends, devices and automation. **Sounds** opens the real instrument/sample browser. Custom keyboard bindings take precedence. Recording/finish-take UI stays available and locks pattern edits and placement until safe.

Use **Channels** on narrow windows to expand the project bank. A single source channel keeps a stamped beat on its own instrument. The workspace is deliberately session-only; songs, preferences and file format need no extra workspace state.

## Verification

- `cargo test -p daw-ui pattern_desk` exercises edit→place→undo→reopen, stale note protection, time signatures and occupied spans, capture guards, the full native window at 1280 and 600 logical points, and keyboard navigation. A virtual engine test seeks to a real phrase and verifies finite non-silent samples on both stereo channels.
- The PR's **Pattern Desk preview** workflow builds the native desktop and plug-in host and uploads matched Classic / Rack / Playlist frames, a compact high-DPI pair, a Mixer frame and a silent walkthrough of actual widget input. The gallery runs on software graphics and a clocked 48 kHz virtual JACK output, not a physical interface. The PNGs and MP4 are review artifacts rather than production assets. No FL Studio artwork, fonts or resources are used.
