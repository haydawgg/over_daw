# OverDAW

OverDAW is a free app for making music on Windows, macOS and Linux. Program beats, play
instruments, record your voice or guitar, arrange a song, mix it and export it, all in one window.

![A song playing in OverDAW, with the tracks on top and the notes of one clip below](docs/images/arrange.webp)

**New here?** [Install it](#install-overdaw), [check your sound](#check-your-sound), then
[make your first song](#make-your-first-song).

## Install OverDAW

Download the file for your computer from the
[latest release](https://github.com/haydawgg/over_daw/releases/latest).

| Your computer | Download the file that ends in | Then |
| --- | --- | --- |
| Windows (64-bit) | `x64-setup.exe` | Run it. OverDAW appears in the Start menu. |
| Mac with Apple silicon (M1 or newer) | `aarch64.dmg` | Open it and drag OverDAW to Applications. |
| Mac with an Intel processor | `x64.dmg` | Open it and drag OverDAW to Applications. |
| Ubuntu, Debian or Mint | `amd64.deb` | Install it with `sudo apt install ./` and the file's name. |
| Other Linux (64-bit) | `x86_64.AppImage` | Make it executable, then run it. It needs FUSE 2 (`libfuse2`). |

On a Mac, you need macOS 11 or newer. Skip the "Source code" files, which GitHub adds to every release.

The installers aren't signed yet, so your computer warns you the first time:

- **Windows** says "Windows protected your PC". Choose **More info**, then **Run anyway**.
- **macOS** says it can't check the app. Open **System Settings → Privacy & Security** and choose
  **Open Anyway**.

This release is [OverDAW 1.4.0](docs/releases/1.4.0.md).

## Check your sound

OverDAW fills your screen when it opens. Press **F11** to use it in a window instead.

The first time you open it, it asks you to set up audio.

1. Pick your speakers, headphones or audio interface beside **Output**.
2. Click **Play test sound**. If you hear it, click **Continue**.

You can come back at any time with **Audio & MIDI** at the top right. If you hear clicks or
dropouts, open **Advanced** there and choose a larger buffer. For a MIDI keyboard, open the **MIDI**
tab and check that your keyboard is listed and ticked.

## Make your first song

### 1. Start a beat

![The start screen, with Make a beat, Sketch a song, Record audio and Empty project](docs/images/start-screen.webp)

On the start screen, choose **Make a beat**. You get drums, a bass line and a reverb, looping over
four bars. (**File → Start Screen…** brings this screen back.)

Press **Space** to play and pause. While it plays, change the beat:

- Click a square to add or remove a hit.
- **Shift+click** a square for a louder, accented hit.
- Click a drum's name, then drag across the bars at the bottom to set how hard each hit lands.

![The drum grid in Patterns, with a row for each drum and a column for each step](docs/images/patterns.webp)

### 2. Change the notes

Click **Arrange** at the top. Each row is a track, and each colored block is a clip. Click
**Bass Line** to see its notes below.

- Drag a note to move it, or drag its edge to change its length.
- Choose **Draw** to add notes and **Erase** to remove them.
- Press **Q** to line the notes up with the grid.

To add another part, press **Ctrl+T** for a new instrument track, double-click its empty lane to make
a clip, and draw some notes. Choose its sound on the **Instrument** tab at the left, or open
**Browser → Instruments → Presets** and use the up and down arrows to listen.

### 3. Turn the loop into a song

1. Click a clip, press **Ctrl+A** to select them all, then **Ctrl+D** to place a copy after them.
   Repeat until the song is long enough.
2. Press **/** to switch the loop off, so that playback runs to the end.
3. Select the last drum clip and press **Alt+V** to add a variation after it. Changing the
   variation leaves the original alone. It opens in **Patterns**, so click **Arrange** to go back.
4. Click **+** beside **Sections** to name the parts, such as Intro, Verse and Chorus. Drag a
   section to move its music on every track.

### 4. Mix it

Click **Mixer** at the top.

- Drag the faders until you can hear every part. Keep the Master meter out of the red.
- Raise the **Reverb** bar on a track to put it further back in the room.
- **+ FX** adds an effect, such as EQ or a compressor. **HPF** clears low rumble.
- Click a track's name to see its effects. While there is room, they open beside the faders.
- **M** mutes a track, and **S** plays it alone.

![The mixer, with a fader and meter for each track and the Master at the right](docs/images/mixer.webp)

### 5. Save and export

Press **Ctrl+S** to save. Then click **Export**, keep **High-quality WAV**, and click **Export…** to
choose a name. That file is your finished song.

![The Export window, with High-quality WAV, Share MP3 and Separate tracks](docs/images/export.webp)

**Share MP3** makes a smaller file. It needs [ffmpeg](https://ffmpeg.org/) on your computer.

To name the song inside OverDAW, click its title at the top. Before you move a song to another
computer, choose **File → Collect All Media & Save…** so its folder holds every sound it uses.

## Record a voice, guitar or keyboard

1. Choose **Track → Add Audio Track** for a microphone or guitar, or **Track → Add Track** for a
   MIDI keyboard.
2. For audio, open **I/O & Routing** at the left and choose your microphone or instrument beside
   **Rec Input**. Put headphones on first if **Monitor** is lit, so the speakers don't feed back.
3. Press **R** to record and **Space** to stop. The arrow beside the Record button has the count-in
   and metronome.

Recording over a clip keeps the old one as an earlier take. Click the **Take** label on the clip to
see them all, and drag across one to use it there. **Save as A** keeps that choice, so you can try
[another version](docs/using-overdaw.md#versions-of-a-part) and come back. Both work for a vocal and for
a part you played on a keyboard.

No keyboard? Click the piano icon at the top and play with your mouse, or switch on **Computer Keys**
to play with your letters. If you play something good without recording, **Transport → Capture Recent
MIDI** saves it, and **Idea History** brings back earlier phrases until you close the song.

## Add sounds, instruments and effects

- **Samples:** click **Browser**. It starts with drum sounds you're free to use, and **Add Folder…**
  adds your own. Drag a sound onto a track. **Match tempo** plays loops at your song's speed.
- **Built-in devices:** OverDAW comes with drums, a Drum Rack, FM keys, a sampler, EQ, compressor,
  limiter, reverb, delay and more. See [the full list](plugins/README.md).
- **Your own plug-ins:** open **Browser → Instruments** or **FX** and click **Scan**. OverDAW loads CLAP
  plug-ins everywhere, VST3 on Windows, Linux and Apple silicon Macs, Audio Units on Apple silicon
  Macs, and LV2 on Linux.

## Turn a recording into notes

**File → Import Audio to MIDI…** listens to an audio file and writes the notes for you. Recordings of
one clear instrument work best, so check the result by ear. The **Beatboxing** choice is
experimental: it learns your own kick, snare and hi-hat sounds first. See
[Audio to MIDI](docs/AUDIO_TO_MIDI.md).

## Get ideas from Co-Producer

Click **Co-Producer** at the top (**AI** in a smaller window). Select a clip to see small
suggestions for it.

1. Stop playback and click **Preview** on a suggestion.
2. Switch between **Original** and **Proposed** to hear both.
3. Click **Apply** to keep the change, or **Discard** to leave your song as it was.

![Co-Producer beside a song, suggesting two changes to the kick drum](docs/images/co-producer.webp)

These suggestions run on your computer, with no account and no internet connection. On the
**Review** tab, **Check song** listens for sounds that get in each other's way and offers a cut
you can compare first. It hears other companies' plug-ins too. If one of them stops working, the
check goes on without it and tells you which track it couldn't measure.

You can also connect an AI app of your own. That's off until you choose **Setup → Allow AI clients**,
and you decide whether it can look, suggest or edit. Letting it hear short excerpts of your song, or
see pictures of the sound, takes a separate switch that starts off. See the [Co-Producer guide](docs/mcp/README.md).

## Play sections live

**Perform** turns your sections into pads. Click one, or press **1** to **9**, and the song moves
there on the next bar. **Mixer → Field** shows the tracks as dots you can drag to set their level and
position. See [Sound Field and Cue Desk](docs/live-views/README.md).

## Choose a look

**View → Appearance…** has five themes and a choice of accent color. **View → Interface Size →
Zoom In** makes everything larger.

![The five themes: Midnight, Graphite, Ember, Pine and Plum](docs/images/themes.webp)

## Handy shortcuts

On a Mac, use **⌘** for Ctrl and **⌥** for Alt.

| Press | To |
| --- | --- |
| **Space** | Play or pause |
| **Home** | Stop and go back to the start |
| **R** | Record |
| **Ctrl+Z** | Undo |
| **Ctrl+S** | Save |
| **Ctrl+T** | Add an instrument track |
| **Ctrl+D** | Duplicate what's selected |
| **Ctrl+E** | Split a clip at the playhead |
| **C** | Metronome on or off |
| **/** | Loop on or off |
| **Ctrl+K** | Find any command by name |
| **F1** | See every shortcut, and change them |
| **F11** | Full screen on or off |

## If something goes wrong

- **No sound:** click **Audio & MIDI**, choose your output and click **Play test sound**. Check that
  no other track has **S** switched on.
- **Undo didn't go back far enough:** **Edit → History** lists your steps.
- **OverDAW closed by itself:** open it again. It offers to restore your unsaved work, though the last
  few moments can be missing.
- **A sound is missing from an old song:** choose **File → Missing Media…** and point to its folder.
- **A plug-in causes trouble:** in **Audio & MIDI**, turn on **Safe mode** to open songs without
  other companies' plug-ins.

Still stuck? [Open an issue](https://github.com/haydawgg/over_daw/issues) and say what you did, what
happened and which computer you use.

## Learn more

- [Using OverDAW in more detail](docs/using-overdaw.md): arranging, punch recording, submixes and more
- [Patterns, step by step](docs/pattern-desk/README.md)
- [A tour of the main screens](docs/studio-workflow/README.md)
- [Saving and recovery](docs/saving-and-recovery.md)
- [What's new in 1.4.0](docs/releases/1.4.0.md)

Want to build OverDAW or change its code? See [Building and developing OverDAW](docs/development.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
