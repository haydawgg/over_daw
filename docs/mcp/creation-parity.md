# Co-Producer: what can I make without touching the desktop?

This is a workflow inventory of the creation tools, not a certification of the entire app. **Full** means the particular operation in that row can be completed; it does not mean its entire editor is exposed. **Partial** means another step still needs the desktop. **Absent** means there is no direct MCP operation for the named task. Routing, plug-in hosting, recording/takes, and OS devices are separate surfaces.

| Musical task | Coverage | What works, and what does not |
|---|---|---|
| Place a found loop/one-shot on an ordinary source track | **Full within bounds** | Search → preview the exact path, track and time → apply → inspect → Undo/Redo. A previous search is required, not an arbitrary filename. The project references the file. See limits below. |
| Edit an existing audio event | **Partial** | Move, copy, split, trim, resize, gain, fades and eligible stretch. Read file path, source window and offset, timeline start/end, loop length, fade curves, pitch/stretch and warp-pin count. No general warp-pin/transpose editor. Aligned microphone groups share atomic split, start trim, resize, move and mute through `edit_audio_clips`; explicit group move/copy is available through `place_arrangement_clips`. Partial, ambiguous or differently sliced groups are refused. |
| Set down a MIDI part, change notes or program a drum phrase | **Full for notes/hits** | Note creation, ID-targeted edits, transforms and quantization. Pattern A–D/chain, per-lane step grids (1/16, 1/16 triplet, 1/32, 1/8 triplet), swing, lane content, chance, repeats, velocity, accent, and timing nudges are editable; clip-detail reads notes/hits. Treat bounded batch actions, not GUI pointer gestures, as the goal. |
| Shape note expression after programming a phrase | **Full for active-take controller points** | Read pages by ID; propose additions, changes and removals on distinct MIDI channels. Covers CC 0–119 (including sustain, mod, slide, expression), signed pitch bend, key/channel pressure and program change. A source change affects all loop repetitions only with explicit consent. |
| Arrange clips and song sections | **Partial** | List/add/rename/move/copy/duplicate/delete sections; split, move or duplicate existing clips by ID. A Pattern Desk-style bar-5 duplicate can be changed independently. Move/copy MIDI and audio across source tracks (including whole linked audio groups). No general arbitrary-range insert/delete-time or MIDI clip join. Section editing is not a substitute for an arbitrary selection. |
| Set up tracks | **Partial** | Create source/group/return tracks, mount instruments, set mixing/routing, delete. A VCA, reordering existing tracks and loading/saving a track template are desktop workflows, not covered by ordinary create-track. |
| Work with a sample library | **Partial** | Search the local index, favorites or supplied folder; load a Drum Rack pad or place eligible local audio on the timeline. No MCP library organization, long timeline-media ingest above the bounds, or change to ownership of the source file. |
| Check a draft beat for production problems | **Full for MIDI and clip layout** | `beat_report` flags flat velocity, rigid hats, static parts, unchanging loops, missing fills, kicks under sustained bass, out-of-key or sub-C1 notes, duplicate notes and a flat arrangement. It does not hear plug-in sound or recorded audio; `bounce_and_analyze` measures the render. |
| Read musical context | **Partial** | Song/track overview, selected region, sections, note/hit details, chord analysis, meter and tempo. No complete event-by-event project transcript: audio detail reads the project, not disk availability or what a live plug-in sounds like. |
| Exchange MIDI files | **Partial** | [Inspect a MIDI file, stage one clip or export a clip](midi-and-journal.md) with `inspect_midi_file`, `import_midi_clip` and `export_midi_clip`. Full arrangement exchange remains a desktop workflow. |
| Transcribe audio to MIDI | **Absent as a direct MCP workflow** | Use the desktop audio-to-MIDI workflow. |

## A practical sample-to-arrangement pass

1. Search for the file. Pick the exact `samples[].path` with `timeline_eligible: true`. Ask for a narrower search when the returned list is partial. Keep the source file where you want it permanently; moving it later can require relinking.
2. Get the destination's numeric ID and start tick from session context. To create a track and place in one Undo, precede the action below with `create_track` and use `{"from_action":"1/track_id"}` as the target.
3. Preview (example IDs and paths below are placeholders):

   ```json
   {"dry_run":true,"actions":[{"tool":"place_audio_sample","args":{"track_id":12,"start_tick":3840,"sample_path":"/music/samples/voice.wav"}}]}
   ```

4. Inspect `changes` and the per-action receipt. Apply just that preview ID; if the song changed, re-preview. `get_audio_clip_detail` requires *both* IDs and never opens the source file. It reports timeline time separately from the source offset/length. Render with the normal strict missing-media behavior; Undo removes the event without touching the media.

Only the last 512 eligible paths returned in this app session are remembered. The same path is decoded once per request; a batch can contain at most 16 distinct sample inputs, 4,000,000 decoded stereo frames total (about 83 seconds at 48 kHz; ordinary pads still cap at 480,000). Timeline placements must end within the first 24 hours. Larger media still belongs in desktop Import Audio. Read-only mode permits search/detail, not placement; recording and conflicting gestures block edits as usual.

## Place a phrase or a linked take

1. Call `get_clip_edit_scope` with `kind`, `track_id`, and `clip_id`. For audio, use every returned microphone, not the next track by index. MIDI returns only the selected clip.
2. Propose `place_arrangement_clips` with an absolute `start_tick`, `operation: "move"` or `"copy"`, `automation: "leave_on_tracks"`, and an array of exact triples: `{"track_id":12,"clip_id":30,"to_track_id":36}`. Moves retain IDs; a copy creates independent IDs, including MIDI notes/controllers on all takes.
3. Inspect the individual `affected` rows before accepting. Mixer automation, inserts and instruments belong to their original tracks. Explicit MIDI channels travel with the clip; track-following events use the new track. Only empty destination spans within 24 hours are accepted. Keep each microphone on its original row, or map **all** rows one-to-one into a separate complete destination edit group. Mixing a lone unlinked audio clip into a grouped track, swapping microphones within a single group, and transfers that cannot preserve alignment are refused.

## Next parity step

**File interchange:** use desktop-approved source/destination handles. Preview the import track mapping and tempo changes; export without overwriting an existing file. Compare a two-track mixed-meter round trip including CC data. Long audio imports need a cancellable streaming path rather than lifting the in-memory decode ceiling.

Code reference: [public tool schemas](../../crates/daw-mcp/src/protocol.rs), [clip/section actions](../../crates/daw-mcp/src/tools/production.rs), [native timeline import](../../crates/daw-ui/src/media.rs), [native piano-roll lanes](../../crates/daw-ui/src/piano_roll/mod.rs), [project time editing](../../crates/daw-core/src/model/time_edit.rs).


**Verification for expression and cross-track placement:** the Linux fixtures use
public JSON-RPC, the native desktop HTTP endpoint, native save/reopen, raw Standard MIDI
File events and a real 48 kHz bounce of a two-microphone transfer. The corresponding
tests are `expression_placement.rs` in `daw-mcp/src/tools/tests` and
`expression_placement_tests.rs` in `daw-ui/src/coproducer`. The piano-roll lane
draws independent channels separately; hover a visible point for its channel,
tick, value and stable ID. None of this tests a physical MIDI or audio interface.
