# Using OverDAW in more detail

The [README](../README.md) takes you from installing OverDAW to an exported song. This page
goes further into starting from an old project, capturing ideas, arranging, punching in and mixing.
On a Mac, use **⌘** for Ctrl and **⌥** for Alt.

## Find your way around

On wide screens, switch between **Arrange**, **Patterns**, **Mixer** and **Perform**
in the header. Smaller windows keep the two main views and offer [Patterns](pattern-desk/README.md)
from View and Cue Desk from the Sections lane. The beat starter opens the rack.

OverDAW opens full screen. Press **F11**, or choose **View → Full Screen**, to switch
between full screen and a window. To always start in a window, set the
`OVERDAW_WINDOWED` environment variable to `1`.

In Arrange, use **Tracks**, **Split** or **Editor** to change how much of the song
you see. Double-click a MIDI clip below its title to reveal that point in the
piano roll. **Link** follows arrangement and cue seeks inside the selected clip.
The fit button sizes the clip to the available width. Click again to reset zoom.
In Mixer, the channel width menu offers **Compact**, **Standard** and **Expanded**.
When the strips leave room, the selected channel's filter and effects open beside
them, with **EQ** and **Compressor** one click away.
See the [desktop walkthrough](studio-workflow/README.md) for full-size examples.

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

### Linked phrases

When a part comes back, such as a chorus bass line, link its copies. Change
the notes in one and the others follow.

- To make a linked copy, select a MIDI or step clip and press **Alt+D**, or
  right-click it and choose **Duplicate Linked**. Any later copy of a linked
  clip is linked too, however you make it.
- If the song already has identical copies, select them, right-click one and
  choose **Link Matching Clips**.
- Linked clips show a chain mark. Selecting one shows how many copies it has.
- **Make Independent** lets one copy go its own way and leaves the others
  linked.

The copies share their notes, controllers, takes and step pattern. Position,
track, length, loop, mute, color and name belong to each clip, so you can
delete, move, mute or shorten one without touching the rest. A shortened copy
hides the end of the phrase and still follows the part you can hear.

Some edits can't stay shared: splitting a clip, trimming its front, joining
it to another, or adding or removing time in the middle of it. The clip you
edited becomes independent, the others stay linked, and the status bar says
so. Undo links it again. Audio clips can't be linked.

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

## Patterns and sounds

- **Alt+V** or **Transport → Make Variation** opens an independent copy of the selected MIDI or step clip for editing. Pick the destination in Playlist or use the next bar boundary after the clip.
- **Transport → Loop Pattern** plays the full mix over the selected clip. Press it again while that range plays to turn looping off. **Ctrl+L** (**⌘L** on Mac) still sets the loop from the selection.
- In **View → Patterns → Playlist**, drag a clip to copy it, **Paint** to repeat, or **Erase** to remove whole MIDI clips. **Esc** cancels a drag. One Undo reverses a whole stroke.
- **Browser → Instruments → Presets** lists factory patches for Drums and FM Keys. **↑/↓** auditions, **Esc** stops preview, and **Replace** or **+ Track** applies the selected sound.

## Play without a click

Record with the metronome off, then let the song follow you, so drums and
MIDI added later fit what you played.

1. Select the recording and choose **Clip → Set Tempo from Recording…**, or
   right-click the clip. OverDAW finds the beats and draws them on the
   waveform. Yellow beats are the ones it is unsure of.
2. Press **Listen** to hear the recording with a click on each beat, higher
   where a bar starts. Nothing in the song has changed yet.
3. Fix what sounds wrong. **Half** and **Double** change how fast it counts,
   and typing a speed looks again near it. **Shift ½ Beat** helps when the
   clicks land between your beats. Drag a beat to move it, double-click to add
   one, and right-click a beat for **Start a Bar Here** or **Delete Beat**.
   If the bars slip after a pause, delete or add a beat inside it.
4. **Set Song Tempo** puts the bars on your beats. One **Undo** takes it back.

Recordings keep their sound and speed. If you started after some silence or a
pickup, every recording moves later together so your first full bar starts on
a bar line. **Follow Smoothly** keeps the grid within 10 ms of each beat.
**Meet Every Beat** copies every early or late one.

MIDI either stays on its bars, for parts written on the grid, or stays with
the recording, for parts you played along to it. Step patterns, loops and
clips with **Follow Tempo** on always stay on their bars. Music on bars before
the recording keeps its tempo, and only the bar before your first beat
stretches to meet it.

Playing with no steady beat can't be followed, and very syncopated drumming
or slow 6/8 can fool it, so listen before you set the tempo.

## Tracks, takes and shortcuts

- **Track → Add Audio Track** (**Ctrl+Shift+T**) makes a track that records
  your audio input. **Ctrl+T** adds an instrument track.
- Arming follows the selected track. Arm two or more tracks to keep your own
  setup, or turn off **Track → Arm Follows Selection**.
- Recording over a clip replaces it for that stretch. A clip with the same
  start becomes an earlier take you can switch back to, and so do the takes of a
  vocal or keyboard part built from several; anything else covered is cut or muted, not
  deleted. MIDI **Overdub** merges instead: what you play goes into the takes you hear.
- With an audio track selected and no clip, the editor shows the take while you
  record: its time, input level, loudest point and waveform.
- Select an audio clip to edit it. Drag the flags at the ends of the waveform for
  fades. **Strip Silence**, **Normalize** and **Reverse** are above it. **Fit
  Height** draws a quiet take taller without changing its sound.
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

## Versions of a part

This works for anything you record, from a microphone or from a MIDI keyboard.
Sing or play a few takes over the same bars, then click the **Take** label on the clip to
open its lanes. Drag across a lane to use that take there, or click it to use it
for the whole clip.

- **Save as A** above the lanes keeps what plays now. Record or pick on, then save
  B. Click **A** or **B** to switch; each switch is one undo step.
- The button of the version you hear is filled in, and the tag beside the track
  name shows it too. **A, edited** means something changed since you saved it:
  **Save to A** keeps the change, and clicking the button drops it.
- Right-click a version to rename or delete it. The takes stay either way. The
  same choices are in the tag's menu and under **Take Versions** in the clip menu.
- A version remembers the clips on its track: which take plays where, with its cuts
  and mutes, and for audio its fades, gain and stretch too. It doesn't cover effects,
  the fader, automation or step patterns.
- A take you record later shows up in the lanes of older versions as well. If it
  sits where an older version has no room for it, it is muted, not removed.
- Record over a part built from several takes before saving it, and it is kept
  for you as **Before take 4**.
- Move or copy whole bars and the versions go along. Audio tracks in one **Edit
  Group** save and switch together.
- If a recording is missing, nothing switches, and the message names the bars
  and the file.

With a MIDI keyboard there is a little more to know:

- If you overdub or edit notes after saving, those notes are in no version yet. Switching
  keeps them for you as **A edited**, so nothing you played is lost. With 32 versions
  already there is no room for that, and the switch says so instead.
- A MIDI clip with only one take has nothing to choose between. Switching leaves its
  notes as you last edited them.
- Switching changes linked copies of the part as well, on any track, like every other
  edit to a linked clip. To keep a copy as it is, choose **Make Independent** first.

A song with versions opens in OverDAW 1.3 and 1.4 with all its clips and takes; saving
it there drops the saved versions.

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
