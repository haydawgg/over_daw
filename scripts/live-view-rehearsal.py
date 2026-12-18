"""Trace controls in the real reference frames, then feed these gestures to the desktop binary."""
import json
import statistics
import sys
from pathlib import Path

from PIL import Image

gallery, profile = map(Path, sys.argv[1:])

def pixels(image, color):
    return [(x, y) for y in range(image.height) for x in range(image.width)
            if image.getpixel((x, y)) == color]

def span(points):
    return min(x for x,y in points), min(y for x,y in points), max(x for x,y in points), max(y for x,y in points)

def frame(point, **more):
    return {"x": point[0], "y": point[1], **more}

def save(name, data):
    (profile / (name + ".json")).write_text(json.dumps(data))

field = Image.open(gallery/"02-sound-field.png").convert("RGB")
l,t,r,b = span(pixels(field, (14,31,30)))
# Selected source has a mint halo around it; exclude labels, grid and roster.
ring = [(x,y) for x,y in pixels(field,(141,236,182))
        if l+60 < x < r-20 and t+15 < y < t+(b-t)*0.82]
assert len(ring) >= 16, "Selected dot must be visible"
x,y = map(int, (statistics.median(x for x,y in ring), statistics.median(y for x,y in ring)))
to=(x-102,y+45)
frames = [frame((x,y))]*12 + [frame((x,y),left=True)]*2
for i in range(1,16):
    frames.append(frame((round(x+(to[0]-x)*i/15),round(y+(to[1]-y)*i/15)), left=True))
frames += [frame(to)]*16
save("sound-field", frames)

desk = Image.open(gallery/"03-cue-desk.png").convert("RGB")
l,t,_,_ = span(pixels(desk, (37,29,31)))
play=(l+24,t-25)
# Stage Climb, press the same native Play button a musician uses, then queue Rush.
frames = [frame(play)]*10 + [frame(play,key="2")] + [frame(play)]*10
frames += [frame(play,left=True)]*2 + [frame(play)]*8
frames += [frame(play,key="4")] + [frame(play)]*80
save("cue-desk",frames)
