# OverDAW

OverDAW is a desktop digital audio workstation written in Rust. It records and
edits audio and MIDI, hosts CLAP plug-ins (optionally in a separate process),
ships its own instruments and effects, and can turn recorded or imported audio
into MIDI.

On wide screens, switch between **Arrange**, **Patterns**, **Mixer** and **Perform**
in the header. Smaller windows keep the two main views and offer [Pattern Desk](docs/pattern-desk/README.md)
from View and Cue Desk from the Sections lane. The beat starter opens the rack.

In Arrange, use **Tracks**, **Split** or **Editor** to change how much of the song
you see. Double-click a MIDI clip below its title to reveal that point in the
piano roll. **Link** follows arrangement and cue seeks inside the selected clip.
The fit button sizes the clip to the available width. Click again to reset zoom.
In Mixer, the channel width menu offers **Compact**, **Standard** and **Expanded**.
See the [desktop walkthrough](docs/studio-workflow/README.md) for full-size examples.

For an interactive comparison of three experimental interfaces, try the
[Form studies design lab](experiments/form-studies/README.md). The lab is separate
from the desktop application.

For the optional native **Sound Field** stereo mixer and **Cue Desk** section launcher, see the [hands-on preview guide](docs/live-views/README.md).

## Workspace

| Crate | What it holds |
| --- | --- |
| `daw-core` | The project model, editing operations, tempo and meter maps, and project file loading and saving. |
| `daw-engine` | The real-time audio graph, sequencer, synth, effects, audio file decoding, export, MIDI input and output, audio devices, and CLAP hosting. |
| `daw-plugins` | The built-in instruments and effects, listed in [plugins/README.md](plugins/README.md). |
| `daw-transcribe` | Audio to MIDI: stem separation, transcription and import. See [docs/AUDIO_TO_MIDI.md](docs/AUDIO_TO_MIDI.md). |
| `daw-mcp` | Live Co-Producer tools, musical notation, offline analysis and the local MCP bridge. |
| `daw-eval` | `overdaw-beat-eval`: scores how well models make beats with the co-producer tools. See [docs/mcp/beat-evals.md](docs/mcp/beat-evals.md). |
| `daw-save` | Saving projects off the UI thread, crash-recovery snapshots, project-relative media paths and Collect All. See [docs/saving-and-recovery.md](docs/saving-and-recovery.md). |
| `daw-ui` | The egui desktop application. |
| `overdaw-clap` | Packages the built-in plug-ins as `OverDAW.clap` for other hosts. |

## Installing

The current release is **OverDAW 1.2.1**: see the [release notes](docs/releases/1.2.1.md).

Installers for Windows (setup `.exe`), macOS (`.dmg`) and Linux (`.deb`
and AppImage) are built by the
[Release installers](.github/workflows/release.yml) workflow. See
[packaging/README.md](packaging/README.md) for what each one includes, how
to build them locally, and first-launch warnings on unsigned builds.

## Building

The repository pins its Rust version in `rust-toolchain.toml`, so `rustup`
installs the right toolchain on the first build.

On Linux, install the audio and windowing headers, and lilv for LV2
plug-ins, first:

```sh
sudo apt-get install libasound2-dev libudev-dev libxkbcommon-dev liblilv-dev
```

On Fedora the lilv package is `lilv-devel`; on Arch it is `lilv`. To build
without LV2 support (and without lilv), pass `--no-default-features` to
`daw-engine`.

Build the isolated CLAP host and run the app:

```sh
cargo build --release -p daw-engine --bin overdaw-plugin-host
cargo run --release -p daw-ui
```

On Linux, keep `overdaw-plugin-host` beside `daw-ui` when installing the
release binaries. LV2 plug-ins (from `LV2_PATH`, `~/.lv2`, `/usr/lib/lv2`
and `/usr/local/lib/lv2`) always run inside it, so they also need the
helper. See [docs/linux-plugins.md](docs/linux-plugins.md). The debug helper built for tests is not used by a release
build. Projects with isolated plug-ins need the helper to play them; OverDAW
will not silently switch those plug-ins to in-process playback.

Optional features, passed to `daw-ui`:

- `jack`, `pipewire`, `asio`: extra audio backends.
- `onnx`: neural stem separation and transcription through ONNX Runtime.
  Installers use `bundled-neural`: transcription only, with ONNX Runtime and
  small models as files that `scripts/package.py` adds beside the app.
  `cuda`, `directml`, `coreml`, `rocm` and `migraphx` add GPU providers.
- `youtube`: import audio from a YouTube or other video URL through `yt-dlp`
  and `ffmpeg`. Off by default; check the site's terms before downloading.

## Live Co-Producer

Open **View → Co-Producer → Setup** and choose **Allow AI clients**. The server
starts disabled on a fresh install. Open **Connect an AI client (MCP)** and
choose **Copy stdio MCP config** to connect
a local MCP client, or copy the loopback HTTP URL and bearer token. Keep the
token private. The stdio bridge connects to the most recently published window
on its first live request. Reconnect and inspect the project again after
switching windows or opening another project.

Choose **Read-Only Lock** to inspect a song, **Propose only** to let a client
stage and audition ideas while you control Apply and Discard, or **Edit** to
allow direct edits, transport control and exports. The choice is saved for
future sessions. Changing modes does not retract an export already started.

For local suggestions, open **View → Co-Producer clip ideas** or choose
**Ideas → Clip** in Co-Producer. Select a MIDI or audio clip. The sidebar
uses the closing one or two bars, meter and section markers to suggest a
specific change. Pause and click **Preview** for a matched comparison.
Use **Verify other bars** to check the rest of the song before applying.
**Discard** leaves the song alone. **Allow AI clients** can stay off.

For repeated phrases, open **View → Co-Producer arrangement**. Choose a
return under **Vary this repeat**, pause and click **Try variation**.
Compare Original with up to two changes to timing, note length or dynamics.
OverDAW checks the full song before allowing Apply. Keep Original discards
the trial. Applying one version creates one Undo step.

The local scan shows one recurring phrase per eligible track. It compares
1–8 consecutive, occupied bars of plain MIDI by meter, pitch, start, length,
velocity and channel. The first occurrence stays untouched. Loops, step
patterns, takes, trimmed starts, clips with controller events, overlapping
clips and notes held across bar lines are excluded. Dense projects can
produce partial results. No AI connection or section markers are needed.

For a section transition, open **View → Co-Producer arrangement**, choose
**Transitions**, then pick a section boundary. Pause and click **Compare
transitions**. The comparison covers the outgoing bar and the first bar of
the next section. Only the outgoing bar receives MIDI edits. Available
options depend on the notes in that bar.

- **Drum fill** adds hits in free subdivisions of the last beat using a drum
  sound already present. A separate one-beat clip keeps loop sources intact.
- **Build** raises velocity across recent attacks or pulses a held chord
  on its original pitches and channels.
- **Breakdown** clears the last beat on one track by shortening held notes
  and dropping attacks on that beat.

Transitions need a marker on a bar line and a full bar before it. Builds
and breakdowns use the same plain MIDI restrictions as repeated phrases.
The scan can use a drum loop or step pattern for a fill. Review each option
against Original, then apply one verified edit or choose **Keep Original**.

Open **View → Co-Producer arrangement → Energy** to see how activity
changes across the song. Click or drag across the graph to inspect a bar.
Amber marks drops of at least 20% from the previous bar. The panel starts
at the largest drop into an active bar, then prefers a steady stretch of
four or more bars, then the busiest bar. A dip may be intentional.
**Compare lifts** previews an opening accent or a build against Original.
Only the selected bar is edited. When possible, the preview includes the
next bar so you can hear how the change lands.

Each active track counts once per bar. MIDI note starts add their velocity
divided by 100 and by the duration of the bar in seconds. A steady stretch
stays within 5% of its starting score. The graph reflects clip placement
for audio and frozen tracks and includes held notes and MIDI repeats.
It estimates arrangement activity without measuring loudness. Scans cover
up to 4,096 bars and hide the estimate if the event budget runs out.

To explore different endings, select an unlooped single-line
MIDI clip, pause playback and click **Try another ending**. Leave Key blank for
an estimate or enter a tonic and choose Major or Minor. Compare the original
with up to two changes to the last note. **Keep Original** drops the trial.
Apply one verified ending to commit it in a single Undo step.

### Inspect the song

Start with **Read-Only Lock** and call `get_overdaw_context`. It identifies the
song, selected track and clip, configured plug-in slots, edit blockers and
catalog scan status without starting a scan. The [Co-Producer guide](docs/mcp/co-producer-guide.md)
is also bundled as the MCP resource `overdaw://guide/co-producer`; stdio can
read the guide even when the desktop is closed. The [beat playbook](docs/mcp/beat-playbook.md)
(`overdaw://guide/beats`) gives models groove, swing, velocity, fill, low-end and
arrangement rules plus genre recipes in `upsert_drum_pattern` syntax.

For the music near the selection, call `get_musical_context`. By default it
reads one bar around the selected clip or playhead. It returns the selection,
loop, nearby sections, tempo, meter, write blockers and a key estimate for the
focused MIDI track. The compact arrays include column names in the response.
Pass `track`, `start` and `bars` to change the focus. Use `offset` to page tracks
and `note_offset` to page notes. For subsequent requests, pass the returned
`cursor` as `since` to get a summary of changes, with `offset` and `limit` for
paging. While there is a `next_offset`, keep the same `since`: the `cursor` moves
on only with the last page, so no change is skipped. Muted clips are flagged, and
their notes and key are left out. Four recent project baselines are retained in memory. Refresh without
`since` if a cursor expires. Use `get_session_overview` for the full project.

`get_clip_detail` accepts clip-local `start` and `bars`, plus `offset` and
`limit` for notes. For a single drum lane, try `"lane": "kick"`,
`"include_hits": true` and `"include_notes": false`. The exact step objects in
`pattern.hits` include velocity, chance, repeats, accent and nudge.
`analyze_harmony` estimates a major or minor key and per-bar triads from
unmuted non-pattern MIDI. It cannot identify chords in recorded audio.

`beat_report` lints a draft the way a producer would on a first listen, without
decoding audio: flat velocities, hats locked to the grid, parts or whole bars
that never change, no fill before a phrase or section change, kicks under
sustained bass with no sidechain, notes outside the estimated key or below C1,
duplicated notes, and an arrangement where every part plays every bar. Each
finding has a severity (`warn` or `info`), affected bars and a suggested fix
with tool names. It defaults to the whole song; pass `start`/`bars` for a
window or `track` for one part's findings. Every `batch` dry run that changes
notes, clips, mutes or sidechains also returns `beat_check`, listing the
warnings the proposal introduces and resolves.

`search_samples` decodes the first 12 results (up to 24 with `describe_limit`,
within about two seconds, cached by file and modification time) and adds an
`audio` object: one-shot/loop/long, duration, attack and body length, a tone
label with band percentages, a detected pitch with cents for tonal sounds, and
any BPM or key written in the filename. `describe: false` returns names only.
Drum pattern lanes each have a step grid: `upsert_drum_pattern` accepts
`grid: {"closed_hat": "1/16t"}` (also `"1/32"`, `"1/8t"`, default `"1/16"`), so
triplet hats and written-out rolls sit on their real grid. That lane's grid
string has 24, 32 or 12 steps per bar; existing hits move to the nearest new
step. In the step editor, choose a lane's **Grid** in the inspector. Projects
that use these grids still play in older OverDAW versions, which keep the
saved notes but cannot edit those patterns in the sequencer.

`load_drum_rack_pad` with `tune_to: "F"` measures a pitched sample and sets
`pitch_semitones` to the nearest shift onto F (`"F1"` is exact).

Use `list_plugins` when choosing a device. Its first call starts a background
scan of installed plug-ins. Filter by name, kind or format and retry while
`scan` is `running`. Catalog and parameter results are paged.

### Produce and arrange

Unlock editing to stage a batch, play audio or bounce. OverDAW remembers
the lock across restarts. Use numeric IDs when names repeat. A missing or
ambiguous clip, conflicting selectors, or an explicitly empty or invalid
`note_ids` selection will reject an edit. Omit `note_ids` to transform or
quantize the whole clip. Clearing or replacing a clip with takes, controllers
or trimmed data requires `discard_clip_data: true` to erase that material.

| Tool | Use |
|---|---|
| `list_sections`, `edit_arrangement`, `duplicate_section` | Read marker IDs and add, rename, move, copy, duplicate or delete whole sections. Deletion removes music and closes the gap. |
| `edit_clips`, `edit_audio_clips` | Move, duplicate, trim the start, resize, split, mute, unmute or delete by track and clip ID. Muting silences a clip and keeps everything in it. Audio also supports gain, fades and stretch. Stretch preserves the source duration and requires an unlooped clip without warp pins. |
| `edit_automation` | Merge timeline points for volume, pan or a plug-in parameter. Parameter values are normalized from 0 to 1. Create third-party lanes in the desktop first. Passing `replace: true` replaces the lane's points. |
| `edit_drum_hits` | Change individual zero-based steps in a synchronized pattern, retaining unspecified attributes. Steps count on each lane's own grid. |
| `apply_groove` | Align target MIDI starts to the nearest source notes. Choose `source_track`, `source_clip`, optional `source_pitch`, `window_ticks` and `strength`. Repetitions share the edited source. |
| `mix_snapshot` | Capture or recall mixer settings in project slot A or B. Capture overwrites that slot. Preview a recall to compare mixes. |

`set_plugin_params` rejects the whole edit if any target has an enabled
automation lane with points. This applies to track and master plug-ins,
including built-ins in a batch. To use manual values, pass
`"disable_automation": true` in the action's arguments. Only the targeted
active lanes switch off, and their points are kept. The result lists their
parameter IDs in `disabled_automation` (empty when none change). Preview a
batch with `"dry_run": true` to see this list in each action's `result`
before applying it. Undo restores the values and lanes together.

### Compare proposals

A batch applies as one undo step. Use `dry_run: true` and a short musical
`description` to stage it. For example, given a four-bar chorus with marker
7 and a MIDI clip as its first copied clip, the following batch changes only
the last bar of the copy. Obtain actual IDs from `list_sections` and inspect
the proposal before applying.

```json
{
  "label": "Chorus variation",
  "description": "Listen for a softer final bar on the repeat.",
  "dry_run": true,
  "actions": [
    {"tool": "duplicate_section", "args": {"marker_id": 7}},
    {"tool": "edit_midi_notes", "args": {
      "track": {"from_action": "1/clips/0/track_id"},
      "clip_id": {"from_action": "1/clips/0/clip_id"},
      "start_from": "4.1.1",
      "velocity": 55
    }}
  ]
}
```

A top-level action argument can reference a numeric result of an earlier
action. For example, `{"from_action": "1/track_id"}` selects the track
created by the first action. Paths start with a one-based action number and
use zero-based array indexes. Failed edits report the action, tool and argument path. Each new
successful dry run in Edit mode replaces prior proposals by default. Use
`keep_previous:true` to retain up to four alternatives. A fifth retained
preview returns `preview_capacity` with the occupied slots. Discard a choice
before trying another. In Propose only, clients must retain pending proposals.

Pause playback and choose a start bar and 1–8 bars, up to two minutes per
excerpt. **Quick listen** compares one ordinary proposal with Original.
**Verify other bars** also checks the rest of the song. Use **Compare all**
for multiple proposals. Verification stays required once requested, even
after cancellation. Compare **Original** and **Proposed** or A–D with
optional loudness matching.
OverDAW attenuates the louder version using integrated LUFS or an RMS
fallback. The project and history stay unchanged during audition.
**Stop & clear** cancels the render or releases the prepared audio.

Clients can send `audition_preview` with `preview_id` and action `prepare`,
optionally setting `start` and `bars`. Wait a second before requesting
`status`. While it returns `rendering`, double the wait up to four seconds
between requests. On `failed`, inspect `reason`. On `ready`, send `original`
or `proposed` to play through the desktop. Use `matched: false`
for the original levels and `stop` to release the comparison.
`apply_preview` and `discard_preview` take just `preview_id`. Applying one
proposal expires the others. The legacy exact-action replay still works.
Use `get_preview_status` without an ID to list proposals, or with an ID to
read changes or check a recent outcome. The last 24 outcomes are kept until
the server stops or the document changes. Re-preview after edits, Undo or
Redo. Playback alone leaves the proposal valid. Direct batches work in Edit
mode when no proposal is pending.

A successful dry run opens **Review** in Co-Producer. The dock underlines
affected clips in the arrangement. Select a changed MIDI clip to compare notes
in the piano roll. Red marks the old position, green marks the proposal and
amber outlines changes in place. The velocity lane marks proposed levels.
After rendering, **Original** and **Proposed** stay above the scrolling details.
**History** contains the creative journal and activity log.
Review the track and clip IDs, before and after values, and skipped actions.
Choose **Apply** to commit the preview locally or **Discard** to invalidate
its ID. Closing the dock keeps the preview. In Edit mode a client can also
apply it using the ID. The MCP response includes up to 128 rows in `changes` and
the total in `change_count`. The dock shows the full list. Invalid actions
reject the whole batch.

Updating a drum grid preserves manual MIDI by
default. Explicitly passing `replace_modified_midi: true` discards that clip's
manual edits, controllers and takes.

### Check the mix

In **Co-Producer → Production review**, choose **Check song** or **Check loop**.
Follow coverage, cancel or resume a run, jump to a listening cue and stage a
cut at an editable depth. Compare at matched loudness before deciding. An
intentional blend can produce the same measurements as a conflict.

For a full native review, send `analysis_job` with
`{"action":"start","range":"song"}`. Poll `status` with the returned `job_id`
and request `result` to verify the media and read the aggregate report. One
job covers all source tracks, including pairs across the old page boundary.
Use `start_tick` and `end_tick` to recheck a passage with DSP history.
See the [tool examples and schemas](docs/mcp/co-producer-guide.md#background-production-review)
and [validation report](docs/production-intelligence.md).

- `stage_mix` proposes a selective cut, transient change, compressor or room send.
  Dynamic EQ can follow the target itself or another track. The 5 ms lookahead
  version reports its latency to the engine.
- `sound_design` creates new samples and a recipe next to a saved project.
  Map the results to the sampler or a Drum Rack variation group.
- On desktop, compare a saved sibling project with `compare_reference`.
  Choose separate start times and use blind A/B if desired. Save the report
  explicitly to keep the measurements with the project.

### Export a WAV with diagnostics

`analyze_mix` and `bounce_and_analyze` retain the synchronous, paginated
workflow and support supervised external plug-ins on desktop. They measure
aligned activity in isolated stems. Set `musical_review:true` for detailed
spectral profiles, timing, arrangement and listening suggestions.

Supply a new `.wav` path or keep the unique temporary file returned in
`wav_path`. Existing files cannot be
replaced. If a request times out after starting, inspect the project before
retrying.

Expand **Latest bounce** in Co-Producer to see mix levels and track coverage.
The desktop compares each successful bounce with the preceding successful
bounce of the same open song. `comparison` is null on the first bounce or when
`render` differs. This includes the range, tick and sample bounds, sample rate,
WAV format, tail settings and actual frame count. Use the same format for both
renders. Temporary WAVs default to float32 and custom paths default to pcm24.
`comparison.before` and `comparison.after` contain the mix measurements.
`comparison.delta` gives after minus before for peak, RMS, crest factor and
integrated loudness. Missing loudness stays null. Opening another song resets
the comparison even if a previous render finishes later.

`stem_coverage` counts eligible source tracks, measured tracks, failed attempts
and skipped tracks. Each synchronous page measures at most 16 selected
taps until its budget expires. Auto scope can choose top-level buses in large
grouped sessions. Use `stem_scope:"tracks"` for sources or `"buses"` for
groups and returns. VCA faders have no audio tap. With `analyze_tracks` disabled,
all eligible tracks count as skipped. Only measured stems appear in `tracks`.
Check `stem_failures` for render or decode errors. A track silence warning
requires an unmuted track with an unmuted playback clip overlapping the
rendered region, excluding the tail.

### Measure the co-producer

`overdaw-beat-eval` gives a set of beat prompts to a model connected to a
headless OverDAW. It then scores each result for craft (`beat_report`), the
brief (tempo, key, length, parts and the genre's groove), the mix, and
process. Run it before and after a change, then `compare` the two. See
[docs/mcp/beat-evals.md](docs/mcp/beat-evals.md).

## Start a new song from an existing setup

In **File → Start Screen → Recent**, click **Use setup** beside a project,
or **Browse for setup…** to choose another saved project. Clicking the
project name still opens the original.

The new song starts at bar 1 with the same tempo, meter, tracks, folders,
instruments, effects, faders, buses, sends and sidechains. Clips, takes,
automation, markers, record arms and hardware assignments stay behind.
Sampler instruments still reference their existing files. The first **Save**
asks for a new destination. Use **Collect All Media & Save…** to copy
media into the new project folder if the song needs to travel.

## Keep a MIDI idea you played before pressing Record

Play the on-screen piano, Computer Keys, or an armed hardware MIDI input. Click
**Capture** beside the on-screen keyboard, or find **Capture Recent MIDI** in
the command palette. A layered patch becomes one MIDI clip per instrument you
played, even if you selected a different track afterwards. One Undo removes
the entire capture. Holding a note across a loop keeps its played length; the
clip can extend beyond the loop, without being moved to a later bar.

Stopped phrases start at the snapped playhead. During playback, their original
song position is preserved. Capture keeps the newest phrase (a new onset after
four seconds of silence starts another), bounded by 4,096 events, one minute of
incoming event history and eight bars while rolling. This is a per-project,
in-memory safety net, not a substitute for recording a whole performance.

## Arranging a song

Choose **Sketch a song** to try the Sections lane with an Intro, Verse and
Chorus. Each marker starts a section. The last section runs to the end of
the music, rounded up to a bar, and lasts at least one bar.

- Click **+** beside Sections to start one at the playhead. If a section
  already starts there, **+** appends one at the end.
- Click a block to jump to its start or double-click to rename it. Drag
  the small ruler flag to adjust the boundary without moving any music.
- Drag a block to another boundary to move the music across all tracks.
  Hold **Alt** when dropping to insert a copy. Press **Esc** to cancel.
- Right-click to loop, duplicate or move a section. **Remove Section Label**
  keeps the music. **Delete Section and Its Bars** closes the gap.

To copy a clip or a selection, hold **Ctrl** (**⌘** on Mac) and drag the
body of a clip. Check the destination in the preview, then release the mouse
to place the copies. **Esc** cancels. Your clipboard stays intact.

To build a longer groove, select clips on one or more tracks and
**Ctrl+Shift-drag** (**⌘⇧-drag** on Mac) a clip body to the right.
Each step adds a whole copy of the phrase, including its gaps. Check the
count and range, then drop. **Esc** cancels. Or enable a longer loop and
choose **Clip → Repeat Clips to Loop End** (also in Actions and command
search). Only full repetitions are placed; a partial bar or phrase at the
end stays clear. The last copy is selected. **Undo** removes all the copies
together. No music is pushed aside or layered on occupied tracks.
The per-edit limit is 64 repeats and 1,024 new clips.

Press **Ctrl+G** (**⌘G** on Mac) or choose **Transport → Go to Bar…** to
jump without a marker. Type `13` for the start of bar 13, `13.3` for beat 3,
or `13:3:240` for a precise tick. Check the position, elapsed time and meter
before pressing **Enter**. **Esc** cancels. The dialog uses the current
arrangement ruler's range and leaves playback, looping and selection alone.

Click the song overview in the transport to seek or drag the outlined
window to scroll without changing playback. Use the View menu for the
full-width overview when space is tight.

## Mixing several channels together

In **Mixer → Create Submix…**, pick at least two channels with the same
output, name the bus, then choose **Create Submix**. You can also find
the action in command search. The new fader starts at 0 dB and feeds the
original output, whether that's Master, another bus or a direct hardware
pair. Individual faders, inserts, sends and automation stay in place.
The mixer reveals the new fader, and **Undo** restores the prior routes
and removes the bus together. Stop playback or recording before creating it.

### Pattern Desk and sounds

- **Alt+V** or **Clip → Make Variation** opens an independent copy of the selected MIDI or step clip for editing. Pick the destination in Playlist or use the next bar boundary after the clip.
- **Clip → Loop Pattern** plays the full mix over the selected clip. Press it again while that range plays to turn looping off. **Ctrl+L** (**⌘L** on Mac) still sets the loop from the selection.
- In **View → Pattern Desk → Playlist**, drag a clip to copy it, **Paint** to repeat, or **Erase** to remove whole MIDI clips. **Esc** cancels a drag. One Undo reverses a whole stroke.
- **Sounds → Inst → Presets** lists factory patches for Drums and FM Keys. **↑/↓** auditions, **Esc** stops preview, and **Replace** or **+ Track** applies the selected sound.

## Tracks, takes and shortcuts

- **Track → Add Audio Track** (**Ctrl+Shift+T**) makes a track that records
  your audio input. **Ctrl+T** adds an instrument track.
- Arming follows the selected track. Arm two or more tracks to keep your own
  setup, or turn off **Track → Arm Follows Selection**.
- Recording over a clip replaces it for that stretch. A clip with the same
  start becomes an earlier take you can switch back to; anything else covered
  is cut or muted, not deleted. MIDI **Overdub** still merges instead.
- **Alt+M**, **Alt+S** and **Alt+R** mute, solo and arm the selected track.
  **Ctrl+1** and **Ctrl+2** switch between Arrangement and Mixer, **Ctrl+B**
  opens the Browser and **Ctrl+Shift+E** opens Export.
- Window layouts are under **View → Layouts**. Automation write modes and
  MIDI Learn are under **Transport**.
- The Browser shows each sample's tempo and key where it is sure of them,
  read from the file name or the sound. With **Match tempo** on, loops play
  and are added at the song's tempo, and start on the next bar while the
  song plays.
- The Browser starts with **Starter Sounds**, drum one-shots rendered by
  OverDAW's own drum synth and yours to use. Remove the folder like any other.

On a Mac, use **⌘** for Ctrl and **⌥** for Alt.

## Choosing a color theme

**View > Appearance** has five dark themes: Midnight (the default), Graphite, Ember, Pine and Plum.
Each brings its own accent color, or you can pick one yourself. The choice applies at once and comes
back the next time you start OverDAW. Record, mute, solo, meter and track colors are the same in
every theme.

## Record a specific passage with Auto Punch

Hold **Ctrl+Shift** (**⌘⇧** on Mac) and drag on the arrangement ruler.
The red Punch In/Out range is independent of the gold playback loop. Drag
a red locator to resize the range, or press **Esc** before release to
cancel. One completed gesture is one Undo.

To use existing clips as boundaries, select them and choose **Transport →
Auto Punch → Set Punch Range from Selected Clips**. Right-click the ruler
for **Set Punch In Here** and **Set Punch Out Here**. For exact off-grid
positions, use **Go to Bar…** followed by the Punch In/Out at Playhead
commands. All four commands are also searchable and remappable. Open
**Recording options** beside the Record button to see the range or switch
either locator off without discarding its position.

With **Punch In** on, start recording from anywhere. OverDAW seeks to the
locator, or plays the selected pre-roll before it. The take begins at the
locator, not at your previous cursor position. **Punch Out** stops capture.
With Loop on, the punch must be reachable before the loop wraps. Punch
edits are locked from count-in through take finalization.

## Mixing one return at a time

In **Mixer**, choose **Sends on Faders** and pick a return. Each fader now
sets how much of that track reaches the chosen return. Drag it or click
the percentage to type a level. The return meter stays visible as you
scroll. **Main Mix** brings back the volume controls.

Use **Post** for reverb that follows a track's volume, or switch to **Pre**
for an independent headphone level. You can choose Pre before raising
the send from zero. Right-click a fader for automation or MIDI Learn.
If the picker isn't visible yet, add a reverb or delay return first.

## Testing

CI runs the same steps on Linux, Windows and macOS:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build -p daw-engine --bin overdaw-plugin-host
cargo test --workspace
```

The plug-in isolation tests need the `overdaw-plugin-host` binary, so build it
before running the tests. The LV2 tests compile a small test plug-in with the
system C compiler (`cc`, or `$CC`) and skip when there is none.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
