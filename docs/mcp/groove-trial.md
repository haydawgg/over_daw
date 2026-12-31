# OverDAW Co-Producer · A two-bar groove trial

Use this as a control experiment for the [performance tools](co-producer-guide.md#audition-a-groove-with-an-ai-client).
This trial specifies exact ticks and note IDs for a reproducible baseline.
The performance tools use tempo-aware offsets and change dynamics, so expect different results. The numeric IDs, grid, pitches and timing values illustrate one session. Inspect the live project and substitute its values before staging anything.

## Brief for the agent

“Make the backbeat feel more relaxed while keeping the kick steady and preserving the bass pickups. Give me Original, A with a later snare, and B with that same snare plus a little more connection between kick and bass. Let me hear both at matched level. Keep the song unchanged.”

## 1. Find a suitable passage

Call `get_overdaw_context`, `get_preview_status` and `get_musical_context`. Check the project, selection, access, pending previews and write blockers. Inspect only in Read-Only Lock. In Propose only, preserve pending choices and leave Apply and Discard to the musician. For this trial, use a clean set of previews so Compare all contains just the trial. Leave unrelated work intact.

Inspect each clip with `get_clip_detail` and check `get_clip_edit_scope`. Request `include_hits:true` for the drum pattern. Confirm the exact variation, lane grid, pitches, velocities, accents and existing nudges. Check note IDs, controllers, gates and repeat boundaries. Use two bars where all affected occurrences fit inside the audition. Skip this example if editing a shared pattern would change other bars, if the role is ambiguous or if there are no eligible pairs.

The example uses bars 1–2 in 4/4 at 120 BPM, 960 ticks per quarter. Track 11, clip 101 has a one-bar sixteenth drum pattern repeated twice, variation A, backbeat snares on zero-based steps 4 and 12 with zero nudge, and kick pitch 36. Track 12, clip 102 has plain MIDI bass. Notes 201 and 205 are distinct bass anchors, each 24 ticks after a kick. Other bass notes are intentional pickups. Use session facts, never assume pitch 36 means kick.

## 2. Measure the original

Start `analysis_job` with these example arguments.

```json
{"action":"start","start_tick":0,"end_tick":7680,"musical_review":true,"analyze_tracks":true,"intent":{"groove":"loose backbeat, steady kick"},"groove_reference_track":11}
```

Poll the same tool with `action:"status"` and its returned `job_id`, backing off while pending. On completion use `action:"result"` with the same ID. Check `report.musical_review` for coverage, cues and `musicianship.groove.instruments`. Record missing coverage. The reference mean covers the whole drum track. For kick-to-bass gaps, pair the chosen notes to the actual kick events in song time. Keep the signed gap, bass minus kick. Treat straight-sixteenth offsets cautiously for swung and triplet parts.

## 3. Stage each complete direction with batch

**A** moves the two existing snare hits 20 ticks later, about 10.4 ms at this tempo. A nudge is an absolute setting. Preserve existing offsets by adding the intended change to each current value and validating the result. An edit to an empty step would create a hit.

```json
{
  "label": "Later snare",
  "description": "Can the snare relax while the kick keeps its drive?",
  "dry_run": true,
  "keep_previous": true,
  "actions": [
    {"tool":"edit_drum_hits","args":{"track":11,"clip_id":101,"variation":"A","hits":[{"lane":"snare","step":4,"nudge":20},{"lane":"snare","step":12,"nudge":20}]}}
  ]
}
```

**B** starts from the same live project. Repeat A, then move only the two bass anchors halfway toward a kick within 48 ticks. The expected written gap falls from 24 to 12 ticks, about 12.5 to 6.25 ms. Leave pickups untouched. Skip B if the proposed change is silent or unsafe.

```json
{
  "label": "Later snare and closer bass",
  "description": "Does the bass land more clearly with the kick while the pickups still move?",
  "dry_run": true,
  "keep_previous": true,
  "actions": [
    {"tool":"edit_drum_hits","args":{"track":11,"clip_id":101,"variation":"A","hits":[{"lane":"snare","step":4,"nudge":20},{"lane":"snare","step":12,"nudge":20}]}},
    {"tool":"apply_groove","args":{"track":12,"clip_id":102,"source_track":11,"source_clip":101,"source_pitch":36,"note_ids":[201,205],"strength":0.5,"window_ticks":48}}
  ]
}
```

Inspect the staged changes, including any held notes. Verify pitches, note lengths and all other attacks are preserved. A later independent articulation trial can use `edit_midi_notes` with `duration_ticks` to shorten a selected bass release before a kick. Skip ties, intentional overlaps and protected expression. Keep articulation fixed in A and B to isolate the effect of timing.

## 4. Compare and report

With playback paused, use `audition_preview` and the actual preview ID.

```json
{"action":"prepare","preview_id":"REPLACE_WITH_A_ID","start":{"bar":1},"bars":2,"matched":true,"compare_all":true}
```

Poll `action:"status"` with that ID. Inspect current IDs, blockers, outside-range checks, musical changes and `comparison.directions[].before_after`. If a repair replaced a preview, review its new changes. Use `action:"original"` and `action:"proposed"` with each current ID for desktop playback. Use `stop_playback` to retain the comparison.

Compare Original against A for backbeat feel, then A against B for bass placement. Ask which one the musician prefers, including no preference. Report the written timing changes, measured audio changes, and listener feedback separately. Desktop playback alone gives the agent no audio input. Use `analyze_performance` for local evidence, or `listen_to_preview` if the musician has enabled audio sharing and the client accepts audio blocks. Leave both proposals unapplied.
