# Compare returns and sketch a phrase

Start with `list_sections`. Pass a section's `marker_id` and a second ID as `compare_to`. Compare instrumentation, attacks per quarter, timing changes, returning cells, the final gate and trailing rest. A track can be present in the arrangement but muted in the mix. Clip placement alone cannot tell you when an audio tail stops.

Choose `intent: "repeat"` to preserve a groove or repeated hook, `"develop"` to try an answer or `"open"` to leave the purpose undecided. The same musical evidence can support different decisions. Use `listening_cues` for questions and song timestamps. The optional `bounce_and_analyze` musical review includes up to two questions from one adjacent pair of complete sections inside the bounce. Use the section tool to choose any other comparison. The inspection covers up to eight tracks per page, 32 bars per section, 75,000 units of work per track window and 200,000 per request. Use track and offset for closer inspection.

## Try a small decision first

For a repeated four-note line, give `suggest_phrase_contour` a track and clip ID, a bar boundary, and the number of bars. It returns independent changes to the final attack, such as a shorter release or a different chord tone. The rest of the line stays in place. This mode expects plain MIDI with a single line and allows a little legato. If a change competes with a vocal or weakens the groove, keep the original.

For a new sketch, omit clip_id. A track is optional. Providing one returns complete dry-run batches for a new clip. For example, call `suggest_phrase_contour` with

```json
{"key":"Eb","mode":"dorian","chord_degree":1,"low":"Eb4","high":"Bb5","track":"Answer","start":"3.1.1","bars":2,"role":"counter_melody","density":3,"pocket":"behind","seed":7}
```

Use a free destination span. Density counts attacks per bar. Try hook, bass or counter_melody, and straight, behind, push or swing pockets. Set repeat to hold the shape across bars or chromatic to try a semitone approach. A fixed seed reproduces timing and notes. Very narrow registers or low densities can yield similar ideas. These templates do not infer a chord progression or a genre from sound.

Use `get_scale_tones` with the same key, mode, register and chord degree to inspect available MIDI pitches and the diatonic seventh chord. Without a tonic the tools try a major/minor estimate from the selected MIDI. Supply the intended tonic when a short loop is ambiguous. Neither tool changes the song or pending edits.

## Compare at matched level

Stage the returned batch for each candidate you want. They keep existing alternatives, subject to the normal four-preview limit. Add a current preview ID to the returned `audition_preview` arguments. Poll status, review any range repair, and use the new ID if repaired. Check for unintended missing releases before choosing. Switch original and proposed at the same position, or discard all options. Apply only after fresh approval. Undo remains one step.
