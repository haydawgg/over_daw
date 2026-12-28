# Compare returns and sketch a phrase

Start with `list_sections`. Pass a section's `marker_id` and a second ID as `compare_to`. Compare instrumentation, attacks per quarter, timing changes, returning cells, the final gate and trailing rest. A track can be present in the arrangement but muted in the mix. MIDI gate ends are not measured audio releases. `midi_trailing_rest_ticks` ignores audio, while `trailing_rest_ticks` is unknown if a placed audio clip extends past the last gate. An incomplete scan reports unknown rather than claiming a missing track or a section ending.

Choose `intent: "repeat"` to preserve a groove or repeated hook, `"develop"` to try an answer or `"open"` to leave the purpose undecided. The same musical evidence can support different decisions. Use `listening_cues` for questions and song timestamps. They omit tracks with no possible route to the master mix (but a pre-fader send may still be audible). A cue shorter than a full bar has timestamps but no one-bar audition shortcut. The optional `bounce_and_analyze` musical review includes up to two questions from one adjacent pair of complete sections inside the bounce. Use the section tool to choose any other comparison. The inspection covers up to eight tracks per page, 32 bars per section, 75,000 units of work per track window and 200,000 per request. Use track and offset for closer inspection.

## Try a small decision first

For a repeated four-note line, give `suggest_phrase_contour` a track and clip ID, a bar boundary, and the number of bars. It returns independent changes to the final attack, such as a shorter release or a different chord tone. The rest of the line stays in place. This mode expects plain pitched MIDI on an editable, unmuted track, with a single line including any notes held across the start of the selection. A little legato is fine. By default, ending alternatives stay within one octave of the original note, so a bass ending stays in the bass register. If a change competes with a vocal or weakens the groove, keep the original.

For a new sketch, omit clip_id. A track is optional. Providing one returns complete dry-run batches for a new clip; overlapping MIDI or audio, frozen tracks and percussion triggers are not sketch destinations. For example, call `suggest_phrase_contour` with

```json
{"key":"Eb","mode":"dorian","chord_degree":1,"low":"Eb4","high":"Bb5","track":"Answer","start":"3.1.1","bars":2,"role":"counter_melody","density":3,"pocket":"behind","seed":7}
```

Use a free destination span. Density counts attacks per bar. Try hook, bass or counter_melody, and straight, behind, push or swing pockets. Attacks are placed on the bar's own beats, or on eighths or sixteenths when there are more of them, and a counter melody answers in whole sixteenths. `straight` keeps them exactly there; the other pockets lean off that grid on purpose. Set repeat to hold the shape across bars or chromatic to try a semitone approach. A fixed seed reproduces timing and notes. Very narrow registers or low densities can yield similar ideas. These templates do not infer a chord progression or a genre from sound.

Use `get_scale_tones` with the same key, mode, register and chord degree to inspect available MIDI pitches and the diatonic seventh chord. Without a tonic the tools try a major/minor estimate from the selected bars. A named track supplies its own evidence (`estimate_scope: "track"`); a new sketch on an empty destination can fall back to the arrangement (`project_fallback`). For a selected clip with too little evidence, supply a tonic instead. Work-limited key scans also ask for a tonic rather than trusting incomplete evidence. Supply the intended tonic when a short loop is ambiguous. Neither tool changes the song or pending edits.

## Compare at matched level

Stage the returned batch for each candidate you want. They keep existing alternatives, subject to the normal four-preview limit. Add a current preview ID to the returned `audition_preview` arguments. The explicit `compare_all: true` protects audio outside the selected range even with one candidate. A quick single audition without that flag does not check the rest of the song. Poll status, review any range repair, and use the new ID if repaired. Check for unintended missing releases before choosing. Switch original and proposed at the same position, or discard all options. Apply only after fresh approval. Undo remains one step.
