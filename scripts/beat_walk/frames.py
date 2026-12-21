"""Native capture input; no project JSON edits or injected project/recorder state."""
import json
import sys
from pathlib import Path

out, profile = map(Path, sys.argv[1:3])
frames = []


def idle(n=4):
    frames.extend({} for _ in range(n))


def click(target, **extra):
    frames.extend([{"target": target}, {"target": target, "left": True, **extra}, {"target": target}])


def key(name, **extra):
    frames.append({"key": name, **extra})
    idle(2)


def command(query, **extra):
    key("K", cmd=True)
    frames.append({"text": query})
    idle(3)
    key("Enter", **extra)
    idle(4)


def wait_io():
    frames.append({"wait": True})
    idle(5)


def advance(ticks):
    frames.append({"advance_ticks": ticks})


def seek_six():
    key("G", cmd=True)
    frames.append({"text": "6"})
    idle(2)
    key("Enter")


def write(name):
    (profile / (name + ".json")).write_text(json.dumps(frames))
    frames.clear()


idle(14)
click("Kick step 2: off"); idle(6)
click("Kick step 3: off"); idle(6)
key("Z", cmd=True)
click("Full step editor"); idle(8)
key("F7")
key("ArrowRight", alt=True); key("ArrowRight", alt=True)
click("Rack"); idle(6)
key("S", cmd=True, pick=str(out / "bar-1.overdaw.json")); wait_io()
click("Playlist"); idle(8)
click("Place copy"); idle(10)
click("Rack"); idle(6)
click("STEP  /  Step pattern  ·  bar 5"); idle(6)
click("Snare step 3: off"); idle(6)
key("Z", cmd=True); key("Z", cmd=True, shift=True)
# The demo arms the lead while the drums are being edited: with the two apart,
# the chips must name both.
command("toggle piano keyboard")
frames.append({"target": "ARMED Lead Synth"})
# Prove this is an intentional arm change, not just the demo's default lead.
click("Switch to Drums 2"); idle()
click("Arm and monitor this instrument"); idle()
frames.append({"target": "Recording options: ARMED · Drums 2"})
# Selecting another instrument moves the arm with it.
click("Lead Synth"); idle()
frames.append({"target": "Recording options: ARMED · Lead Synth"})
click("● Record into timeline"); idle(7)
key("Slash")  # The four-bar starter loop is on. Record over the second drum phrase.
seek_six()
click("Computer Keys"); idle()
key("R")
advance(240)
frames.append({"key": "A", "pressed": True})    # C4
advance(600)
frames.append({"key": "A", "pressed": False})
advance(960)
frames.append({"key": "L", "pressed": True})    # D5: distinctive final note
advance(600)
frames.append({"key": "L", "pressed": False})
advance(100)
key("Home")  # Stop; record/save use the app, not a fabricated take or file.
# The query also matches "Save as Track Template". Assert the selected
# project action, then press Enter as a musician would.
key("K", cmd=True)
frames.append({"text": "save as"})
idle()
frames.append({"target": "Run Save As…"})  # the selected command, not a similarly named row
key("Enter", pick=str(out / "walk.overdaw.json")); wait_io()
key("Q", cmd=True)  # native quit after Stop and save
write("record")

for name in ("mix", "stems"):
    idle(10)
    key("O", cmd=True, pick=str(out / "walk.overdaw.json")); idle(12)
    if name == "mix":
        seek_six()
        key("Space")  # actual playback on a private device before offline rendering
        advance(5 * 960)
        key("Home")
    command("export audio" if name == "mix" else "export stems")
    click("Export…", pick=str(out / ("walk.wav" if name == "mix" else "stems")))
    wait_io()
    write(name)
