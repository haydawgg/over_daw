# Repeat across a tempo change

Both clips show the same 243 native input frames in the Linux build of OverDAW, captured at 1280×720, 100% UI zoom. The first 2 seconds (opening the test project from Recents) and unrelated panels are cropped from each shareable video. The source was a generated 2-second take, not private media. These are actual app framebuffers, not mockups. The export is silent, at 15 fps; it is not a performance or latency recording.

- **Before:** main `c96a4f83bbefed9502801b16ea4a4b58803d58eb`.
- **After:** fix `a4abb31823208f54d697df3fdd122ec72940d639` (tested tree `e16a0a82176dd8622f4b39f7b48f559dc72b4742`).

## Reproduce by hand

1. Make a 4/4 project at 120 BPM. Put one two-second clip exactly at bar 1 on an otherwise empty audio track. Leave **Follow Tempo** off.
2. Add a 60 BPM change at bar 3. Enable a loop from the start of bar 1 through the end of bar 4 (optional, for testing the loop command).
3. Hold Ctrl+Shift (⌘+Shift on Mac), drag the middle of the clip one bar to the right, pause, then drag one bar farther. Hold before releasing.
4. With Follow Tempo still off, the copy at bar 2 would keep the original beat length. The copy at bar 3 would not. The fixed build explains this during the drag, removes the invalid preview and does not add an Undo step if you release. The loop-fill command is also unavailable and its palette hint explains why.
5. Switch on **Follow Tempo** in the clip editor; repeat the same gesture. Two bar-length copies should commit as one edit. One Undo restores the original.

## Recording timestamps

| Time in cropped video | What to compare |
| --- | --- |
| 00:01.7 | Both builds preview one valid copy. |
| 00:04.1 | Pointer still held. Before shows two numbered ghosts. After shows the tempo warning and no ghosts. |
| 00:05.3 | Pointer released. Only the original remains in both. |
| 00:07.7 | Follow Tempo enabled using the real editor switch. |
| 00:10.9 | Both builds now preview two valid copies. |
| 00:13.8 | The two copies are present after release. |

The images freeze the same held input **before the button is let go**, four seconds into the cropped videos. Automated tests separately exercise linked tracks, exact cursor states, command eligibility, unchanged project and Undo on failure, and successful one-step Undo. No physical audio device or native macOS/Windows input was used.
