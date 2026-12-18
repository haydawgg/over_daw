# OverDAW

OverDAW is a desktop digital audio workstation written in Rust. It records and
edits audio and MIDI, hosts CLAP plug-ins (optionally in a separate process),
ships its own instruments and effects, and can turn recorded or imported audio
into MIDI.

**Alternative workspace:** [Pattern Desk](docs/pattern-desk/README.md) puts a channel rack and bar-based playlist in the native app. Try View → Pattern Desk; the classic view remains the default.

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
| `daw-save` | Saving projects off the UI thread, crash-recovery snapshots, project-relative media paths and Collect All. See [docs/saving-and-recovery.md](docs/saving-and-recovery.md). |
| `daw-ui` | The egui desktop application. |
| `overdaw-clap` | Packages the built-in plug-ins as `OverDAW.clap` for other hosts. |

## Installing

The current release is **OverDAW 1.1.1**: see the [release notes](docs/releases/1.1.1.md).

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
  `cuda`, `directml`, `coreml`, `rocm` and `migraphx` add GPU providers.
- `youtube`: import audio from a YouTube or other video URL through `yt-dlp`
  and `ffmpeg`. Off by default; check the site's terms before downloading.

## Live Co-Producer

Open **View → Co-Producer MCP** and choose **Enable Server**. The server
starts disabled on a fresh install. Open **MCP client connection** and
choose **Copy stdio MCP config** to connect
a local MCP client, or copy the loopback HTTP URL and bearer token. Keep the
token private. The stdio bridge connects to the most recently published window
on its first live request. Reconnect and inspect the project again after
switching windows or opening another project.

An agent's first `list_plugins` call scans the installed plug-ins (CLAP, VST3,
LV2, AU) in the background, as the **Scan** button does; call it again once
`scan` reads `done`. Large catalogs and parameter lists come back in pages:
filter by name rather than paging through everything.

`set_plugin_params` rejects the whole edit if any target has an enabled
automation lane with points. This applies to track and master plug-ins,
including built-ins in a batch. To use manual values, pass
`"disable_automation": true` in the action's arguments. Only the targeted
active lanes switch off, and their points are kept. The result lists their
parameter IDs in `disabled_automation` (empty when none change). Preview a
batch with `"dry_run": true` to see this list in each action's `result`
before applying it. Undo restores the values and lanes together.

Start with **Read-Only Lock** to inspect the arrangement and meters. OverDAW
remembers the lock across restarts. Unlock to edit, control playback or bounce.
A batch is one undo step. To preview it, send `batch` with `dry_run: true`.
Apply by repeating the exact `actions` with the returned `preview_id` and
omitting `dry_run`. Only the latest successful preview is available. It
can be used once. If the song changes, including undo or redo, preview
again. Playback alone does not invalidate a preview. Direct batches still
work when there is no pending preview.

A successful dry run opens **Pending edit** in the Co-Producer window.
Review the track and clip IDs, before and after values, and skipped actions.
Choose **Apply** to commit the preview locally or **Discard** to invalidate
its ID. Closing the window keeps the preview. A client can also apply it
using the ID. The MCP response includes up to 128 rows in `changes` and
the total in `change_count`. The window shows the full list. Invalid actions
reject the whole batch.

Updating a drum grid preserves manual MIDI by
default. Explicitly passing `replace_modified_midi: true` discards that clip's
manual edits, controllers and takes.

`bounce_and_analyze` uses a separate worker. Supply a new `.wav` path or keep
the unique temporary file returned in `wav_path`. Existing files cannot be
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
and skipped tracks. The worker attempts the first 16 sources in project order.
Groups, returns and VCA faders are excluded. With `analyze_tracks` disabled,
all eligible tracks count as skipped. Only measured stems appear in `tracks`.
Check `stem_failures` for render or decode errors. A track silence warning
requires an unmuted track with an unmuted playback clip overlapping the
rendered region, excluding the tail.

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
