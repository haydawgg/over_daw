# OverDAW beat playbook

Production craft for Co-Producer: how to make a beat that feels finished
instead of a quantized loop. Read the [Co-Producer guide](co-producer-guide.md)
for the mechanics (IDs, previews, approval). Everything here is a **starting
point**: the user's ears and requests outrank it.

## The loop: draft, lint, fix, listen

1. **Decide before writing.** Genre, tempo, key (minor unless asked otherwise
   for trap, drill, lo-fi; anything for house), and an 8- or 16-bar phrase
   length. Say them to the user in one line.
2. **Drums first, in variations.** Write variation A (the main groove), B (a
   small change: a moved kick, an extra hat, a ghost snare), and D (a fill for
   the last bar of a phrase). Chain them, e.g. `["A","A","A","B","A","A","A","D"]`
   with `bars: 1`, so 8 bars never repeat one bar eight times.
3. **Bass locked to the kick.** Either start bass notes with kick hits
   (trap, drill, boom bap) or fill the gaps between kicks (house offbeat bass).
   Only one low-end sound should own each moment.
4. **Harmony and melody in the key.** Chords first, then a sparse melody that
   leaves room for a vocal. Call `analyze_harmony` for a MIDI-based key estimate. It considers possible mixer routes during written MIDI note gates, including coinciding enabled fader, VCA, send and master gain automation. Dense routing can return partial evidence; this is neither rendered loudness nor an exact listening analysis (fractional tick and effect/instrument tails are not measured). Inferred scale tones and phrase sketches use the same evidence. Supply the intended key explicitly when the arrangement or effect tails make the evidence ambiguous. Confirmed empty Drum Rack pads and MIDI keys outside its 36–51 addresses are not counted as sounding notes. `beat_report` can include an informational `inactive_rack_hits` finding: load the intended sample or remap the trigger if it should make sound, but keep deliberate placeholder MIDI. An old whole-file sample reference with unmeasured length is still treated as a possible source; the normal bounce checks real media availability.
5. **Arrange in three or more sections.** Plan which tracks play in each
   section before writing clips (see "Three sections, not two" below). An
   intro followed by everything to the end is only two. Drop the kick for a
   bar before the hook, and add a layer in the second half of each section.
   Use `edit_arrangement` / `duplicate_section`.
6. **Run `beat_report`.** It lints the MIDI for flat velocity, robotic timing,
   unchanging bars, missing fills, low-end clashes, out-of-key notes,
   duplicate notes, and arrangements with only one or two sections. Fix every `warn` finding, or tell the user why it stays.
   Every `dry_run` preview that changes notes or clips also returns
   `beat_check`: the warnings that proposal introduces and resolves. Don't
   offer a preview whose `introduced` list you haven't addressed.
7. **Let the user listen before applying.** For contrasting directions, stage
   each draft with a distinct label and keep earlier options using
   `keep_previous: true` after the first. Use `audition_preview` with
   `action: "prepare"` and `compare_all: true` on desktop. Let the user pick
   a version and apply only the approved ID. See **Choose your direction** in
   the Co-Producer guide.
8. **Finish with a bounce of the final version.** A beat isn't done until
   `bounce_and_analyze` (range `"song"`) has run on the version you hand
   over. It checks both the notes and the sound: its `beat_report` field is
   the check of the applied song. If `partial` is true, follow the verdict
   and run `beat_report` on the remaining or shorter ranges. The `loudness`
   verdict says whether the level is right. A draft should land around −14
   to −9 LUFS integrated with peaks at or below −1 dBFS (see "Starting
   mix"). Fix every warning in `beat_report` and `diagnostics` (or tell the
   user why one stays), and bounce again after any change, even a volume.
   Only describe the beat as clean if the last bounce says so.

Stage each complete draft as one `batch` with `dry_run: true` for a single Undo.

## Rules that separate a beat from a loop

**Velocity is the groove.** Never leave every hit at one velocity.

| Role | Velocity |
|---|---|
| Downbeat kick, backbeat snare/clap | 110–127 (`X` accent) |
| Normal hits | 85–100 (`x`) |
| Off-beat hats | alternate strong/weak, e.g. 100 / 70 |
| Ghost notes (snare, kick, hats) | 30–60 (`o`) |

For hats, use step objects to shape a phrase, e.g.
`[{"step":0,"velocity":100},{"step":2,"velocity":68},{"step":4,"velocity":92}, …]`.

**Swing moves only the off 16ths.** OverDAW `swing` delays odd 16th steps
(the "e" and "a" of each beat) by a percentage of a 16th. An 8th-note hat
pattern (steps 0, 2, 4, …) does **not** swing: add 16th hats or ghost notes,
or use `timing` nudges. Converting MPC-style swing: OverDAW swing =
(MPC % − 50) × 2, so 54 % → 8, 58 % → 16, 62 % → 24, 66 % (triplet) → 32.
Swing hats and ghost notes more than kick and snare (per-lane `swing`).

**Use the lane's real grid for triplets and rolls.** `grid` sets a lane's
step size: `"1/16"` (16 steps per bar), `"1/16t"` (24: triplet hat rolls),
`"1/32"` (32: fast rolls and stutters), `"1/8t"` (12: triplet flows). That
lane's grid string then has that many characters per bar, e.g.
`{"grid":{"closed_hat":"1/16t"},"lanes":{"closed_hat":"x..x..x..x..x..x..x..xxx"}}`
is 8th-note hats ending in a 16th-triplet roll. Other lanes stay on 1/16.
Ratchets (`2`–`4`) still split one step; use them for quick flams, and a
triplet or 32nd lane for written-out rolls. Swing only affects 1/16 and 1/32
lanes.

**Push and lay back with `timing`.** One step is 240 ticks. Snare/clap
laid back 10–25 ticks feels relaxed (boom bap, lo-fi, neo-soul); hats pushed
early 5–10 ticks feel urgent (drill, DnB). Keep the downbeat kick on the grid.

**Change something every 4 bars, fill every 8.** Small changes: drop a hat,
move one kick, add an open hat on the last 8th, a snare roll (`'2'`–`'4'`
ratchets) or tom fill in the last bar. Remove elements before a big moment.

**Three sections, not two.** A beat needs at least three sections, each
lasting 2 bars or more and each with a different set of tracks playing.
Variations inside the drum pattern don't count: change which tracks play.
The usual shortcut, an intro and then every track until the last bar, is
only two sections and still sounds like a loop. Plans that work:

| Length | Sections |
|---|---|
| 8 bars | 2-bar intro (drums or melody alone), 4-bar main, 2-bar break (drums out) |
| 16 bars | 4-bar intro (melody and hats), 8-bar hook (everything), 4-bar break or outro (drop the drums, the bass or the melody) |
| 32 bars | 4–8 intro, 8 verse (thinner: no melody or no counter-line), 8 hook (everything plus a layer), 4 breakdown (drums out), 4–8 final hook |

The last section matters most: a breakdown, a verse with the melody out,
or an outro that strips back to one or two parts. To build one, give each
part's clip only the bars it plays (`clip_start` and `clip_length`), or
`split` a clip at the section start with `edit_clips` and `delete` the piece
that should go quiet. Name the sections with `edit_arrangement` markers
(Intro, Hook, Break) so the user can see them.

**Leave space.** Fewer, louder, more deliberate notes beat busy grids. Melody
and chords should not play every 16th; rests are part of the hook.

**Low end has one owner at a time.** If bass or 808 notes sustain under kick
hits, either shorten them, start them with the kick (and drop the kick there),
or put a Compressor on the bass keyed from the kick (`set_sidechain`).
Keep bass/808 between E1 and C3 (MIDI 28–48); sub energy below C1 (24) is
inaudible on most systems.

**Stay in key.** Pick a scale and use it for bass, chords and melody. Natural
minor plus the raised 7th (harmonic minor) covers most dark genres; minor
pentatonic is a safe melody subset.

**Don't duplicate.** `write_midi_notes` defaults to `mode: "append"`. When
rewriting a part, use `mode: "replace"` or edit by note ID, or the clip gets a
second copy of every note.

## Built-in sounds

| Need | Start with |
|---|---|
| Drum kit | `create_track` with `plugin: "drums"` and preset `Studio Kit`, `Punchy 808`, `Crisp House` or `Lo-Fi Crunchy` |
| Custom kit from samples | `drum-rack`, then `search_samples` + `load_drum_rack_pad`. Put closed and open hats in the same `choke_group`. Tune an 808, kick or bass hit to the song with `tune_to: "<key root>"` |
| Bass / sub / 808 tone | `fm-keys` preset `Sub Bass`, or a Sampler with an 808 one-shot |
| Keys | `fm-keys` presets `Classic EP`, `Warm Tine`, `Glass Bell` |
| Other instruments | `gm-player` (General MIDI) or an installed plug-in from `list_plugins` |
| Drum bus | Compressor `Drum Bus Glue`, Saturator `Warm Tape` |
| Space | Reverb `Tight Room` (drums), `Ambient Plate` (keys); Delay `Dotted Eighth` |

Search samples with genre words and instrument names together
(`"808 kick"`, `"dusty snare"`, `"vinyl"`), then **choose by the `audio`
descriptors, not the filename**:

| Want | Look for |
|---|---|
| Punchy kick | `one_shot`, `attack_ms` under ~10, `body_ms` 150–400, tone `sub-heavy` or `balanced` |
| Boomy 808 | `one_shot`, a detected `pitch`, `body_ms` 600+, tone `sub-heavy` |
| Snare / clap that cuts | no `pitch`, tone `balanced` or `bright`, `body_ms` 100–300 |
| Hats | tone `bright`, `body_ms` under ~150 (closed) or 300+ (open) |
| Loop for this song | `kind: loop`, `name_bpm` near the project tempo, `name_key` matching the key, whole `bars_at_name_bpm` |
| Lo-fi / dusty | tone `dark`, lower `peak_dbfs` |

Load a pitched one-shot with `tune_to` set to the key's root (or the bass
note it should play) so it sits in key; the result reports the detected note
and the shift. Only the first 12 results are described by default
(`describe_limit` up to 24), so narrow the query rather than raising `limit`.

## Genre cards

Grids are one bar per lane (`.` rest, `x` hit, `X` accent, `o` ghost,
`2`–`4` ratchets): 16 steps unless the card's `grid` gives that lane another
step size. Pass `grid` and the lanes together to `upsert_drum_pattern`.
Variations and fills are up to you.

### Boom bap — 84–96 BPM, swing 16–24

```json
{"kick":"X......x..X..x..","snare":"....X..o....X...","closed_hat":"x.x.x.xox.x.x.xo"}
```
Lay the snare back ~15 ticks. Sampled or EP chords, 7ths, a 2- or 4-bar loop.
Bass doubles the kick rhythm on the root. Vinyl texture or Saturator.

### Lo-fi hip hop — 70–90 BPM, swing 24–32

Boom-bap pattern with lower velocities (kick ~100, hats 50–80) and a
Lo-Fi Crunchy kit. Jazz chords (maj7, m9, dominant 9), ii–V–I movement, a
sleepy melody with long rests. Snare laid back 20–30 ticks. Low-pass the keys.

### Trap — 130–160 BPM (half-time feel), swing 0–8

```json
{"kick":"X.....x...x.....","clap":"........X.......","closed_hat":"x..x..x..x..x..x..x..xxx","open_hat":"..............x.","grid":{"closed_hat":"1/16t"}}
```
Clap/snare on beat 3 only. Hats on 8ths with written-out rolls: on a `1/16t`
hat lane, `xxx` is a triplet roll across one 8th and `xxxxxx` across a beat;
on a `1/32` lane, `xxxx` doubles a beat's 16ths. Vary the rolls every bar. 808 long notes that start with the
kick, root and fifth in a minor key, with an octave jump at phrase ends.
Dark minor melody: bells, plucks, or a simple 2-note figure.

### UK drill — 138–145 BPM, swing 0

```json
{"kick":"X.........X.....","snare":"........X.....x.","closed_hat":"x.xx.xx.xx.x","grid":{"closed_hat":"1/8t"}}
```
Snare on beat 3 plus an extra hit late in the bar (move it every bar or two).
Hats on a `1/8t` lane (12 steps per bar) give drill's triplet bounce; switch
the lane to `1/16t` for faster triplet rolls. Sliding 808s (pitch bend via
`edit_midi_expression`), minor key, ominous strings or piano.

### House — 120–128 BPM, swing 8–16 on hats

```json
{"kick":"X...X...X...X...","clap":"....X.......X...","closed_hat":"x.oxx.oxx.oxx.ox","open_hat":"..x...x...x...x."}
```
Four-on-the-floor. Offbeat bass (on the "and"), sidechained to the kick.
Chord stabs or a pad, 8-bar phrases, a new element every 8 or 16 bars,
filter automation (`edit_automation`) into drops.

### Techno — 126–140 BPM, swing 0

```json
{"kick":"X...X...X...X...","closed_hat":"..x...x...x...x.","clap":"....x.......x...","ride":"x.x.x.x.x.x.x.x."}
```
Hypnotic: one or two short motifs that evolve by automation, not by new
notes. Changes every 16–32 bars. Rumble/bass sidechained to the kick.

### Drum & bass — 170–176 BPM, swing 0–8

```json
{"kick":"X.........X.....","snare":"....X.......X...","closed_hat":"x.x.x.x.x.x.x.x."}
```
Two-step: kick on 1 and the "and" of 3, snare on 2 and 4. Ghost snares and
shuffled hats carry the energy; push hats early 5–10 ticks. Reese or sub
bass with long notes, pads, 16-bar intro before the drop.

### Reggaeton / dembow — 88–100 BPM, swing 0

```json
{"kick":"X...X...X...X...","snare":"...x..x....x..x.","closed_hat":"x.x.x.x.x.x.x.x."}
```
The dembow 3-3-2 snare is the identity; keep it steady and vary hats and
percussion. Minor-key chord loop (i–VI–III–VII), plucked or synth lead.

## Starting mix

- Kick and snare/clap are the loudest; bass/808 just under the kick; hats
  10–15 dB below the snare; chords and pads under the drums.
- Pan hats and percussion slightly off center; keep kick, snare, bass and lead
  centered.
- Balance the tracks first, with master peaks around −6 dBFS. Then set the
  loudness on the master: `mount_plugin` with `plugin: "limiter"`,
  `track: "master"`, `slot: "effect"`, set its `Ceiling` to −1 dB, and raise
  `Input Drive` until the bounce reads about −14 to −9 LUFS integrated. Built-in
  instruments at default levels usually render near −20 LUFS, which sounds
  weak next to any reference track, so most beats need 6–10 dB of drive.
- `bounce_and_analyze` reports LUFS, peak, spectral balance, possible masking
  between tracks, and a `loudness` verdict with the fix when the mix is too
  quiet or too loud. Read it before claiming the mix is done.
