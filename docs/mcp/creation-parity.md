# Co-Producer: what can I make without touching the desktop?

This is a workflow inventory of the creation tools, not a certification of the entire app. **Full** means the particular operation in that row can be completed; it does not mean its entire editor is exposed. **Partial** means another step still needs the desktop. **Absent** means there is no direct MCP operation for the named task. Routing, plug-in hosting, recording/takes, and OS devices are separate surfaces.

| Musical task | Coverage | What works, and what does not |
|---|---|---|
| Place a found loop/one-shot on an ordinary source track | **Full within bounds** | Search → preview the exact path, track and time → apply → inspect → Undo/Redo. A previous search is required, not an arbitrary filename. The project references the file. See limits below. |
| Edit an existing audio event | **Partial** | Move, copy, split, trim, resize, gain, fades and eligible stretch. Read file path, source window and offset, timeline start/end, loop length, fade curves, pitch/stretch and warp-pin count. No general warp-pin/transpose editor. Of linked edits only an aligned group move is supported; another operation is rejected rather than quietly editing one mic. |
| Set down a MIDI part, change notes or program a drum phrase | **Full for notes/hits** | Note creation, ID-targeted edits, transforms and quantization. Pattern A–D/chain, swing, lane content, chance, repeats, velocity, accent, and timing nudges are editable; clip-detail reads notes/hits. Treat bounded batch actions, not GUI pointer gestures, as the goal. |
| Shape note expression after programming a phrase | **Absent for controller-lane editing** | Piano roll can draw sustain, mod wheel, pitch bend, expression, slide and pressure; note velocity or mixer automation is not a substitute for channel-specific MIDI controller points. |
| Arrange clips and song sections | **Partial** | List/add/rename/move/copy/duplicate/delete sections; split, move or duplicate existing clips by ID. A Pattern Desk-style bar-5 duplicate can be changed independently. No general arbitrary-range insert/delete-time command, cross-track clip move or MIDI clip join. Section editing is not a substitute for an arbitrary selection. |
| Set up tracks | **Partial** | Create source/group/return tracks, mount instruments, set mixing/routing, delete. A VCA, reordering existing tracks and loading/saving a track template are desktop workflows, not covered by ordinary create-track. |
| Work with a sample library | **Partial** | Search the local index, favorites or supplied folder; load a Drum Rack pad or place eligible local audio on the timeline. No MCP library organization, long timeline-media ingest above the bounds, or change to ownership of the source file. |
| Read musical context | **Partial** | Song/track overview, selected region, sections, note/hit details, chord analysis, meter and tempo. No complete event-by-event project transcript: audio detail reads the project, not disk availability or what a live plug-in sounds like. |
| Exchange MIDI files or transcribe a source to MIDI | **Absent as direct MCP workflows** | The desktop MIDI importer/exporter and audio-to-MIDI workflow exist. Offline WAV bounce and writing equivalent note lists are not the same feature. |

## A practical sample-to-arrangement pass

1. Search for the file. Pick the exact `samples[].path` with `timeline_eligible: true`. Ask for a narrower search when the returned list is partial. Keep the source file where you want it permanently; moving it later can require relinking.
2. Get the destination's numeric ID and start tick from session context. To create a track and place in one Undo, precede the action below with `create_track` and use `{"from_action":"1/track_id"}` as the target.
3. Preview (example IDs and paths below are placeholders):

   ```json
   {"dry_run":true,"actions":[{"tool":"place_audio_sample","args":{"track_id":12,"start_tick":3840,"sample_path":"/music/samples/voice.wav"}}]}
   ```

4. Inspect `changes` and the per-action receipt. Apply just that preview ID; if the song changed, re-preview. `get_audio_clip_detail` requires *both* IDs and never opens the source file. It reports timeline time separately from the source offset/length. Render with the normal strict missing-media behavior; Undo removes the event without touching the media.

Only the last 512 eligible paths returned in this app session are remembered. The same path is decoded once per request; a batch can contain at most 16 distinct sample inputs, 4,000,000 decoded stereo frames total (about 83 seconds at 48 kHz; ordinary pads still cap at 480,000). Timeline placements must end within the first 24 hours. Larger media still belongs in desktop Import Audio. Read-only mode permits search/detail, not placement; recording and conflicting gestures block edits as usual.

## Next parity steps, in order

1. **MIDI expression:** page the native clip's controller events, then accept a bounded add/update/remove list keyed by track, clip, channel and event identity. Reject ambiguous same-tick points. Compare sustain/bend on two independent channels in a reopened project/MIDI export, and Undo both in one step.
2. **Arrangement edits across tracks:** one operation with source track/clip IDs, destination ID and an explicit copy/move choice. Reject incompatible/frozen tracks. For linked clips surface every affected member in the preview before enabling anything beyond aligned moves. Test a multichannel recording, group layout and one-step Undo.
3. **File interchange:** use desktop-approved source/destination handles. Preview the import track mapping and tempo changes; export without overwriting an existing file. Compare a two-track mixed-meter round trip including CC data. Long audio imports need a cancellable streaming path rather than lifting the in-memory decode ceiling.

Code reference: [public tool schemas](../../crates/daw-mcp/src/protocol.rs), [clip/section actions](../../crates/daw-mcp/src/tools/production.rs), [native timeline import](../../crates/daw-ui/src/media.rs), [native piano-roll lanes](../../crates/daw-ui/src/piano_roll/mod.rs), [project time editing](../../crates/daw-core/src/model/time_edit.rs).
