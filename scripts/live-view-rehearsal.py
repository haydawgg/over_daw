"""Find controls in the real reference frame or by name, then feed these gestures to the desktop binary."""
import json
import sys
from pathlib import Path

from PIL import Image

gallery, profile = map(Path, sys.argv[1:])

# role::accent() in the default theme, which draws the selected source's handles.
ACCENT = (138,180,248)

def selected_dot(image):
    """The selected source sits midway between its two width handles: upright
    accent bars on one row. Panel backgrounds are shared theme colors, so they
    can't tell the plot from the rest of the window."""
    bars = []  # Each is a list of (x, middle y), one per column.
    for x in range(image.width):
        ys = [y for y in range(image.height) if image.getpixel((x,y)) == ACCENT]
        # Unbroken runs of a handle's height; text and rings only make shorter ones.
        starts = [y for y in ys if y-1 not in ys]
        ends = [y for y in ys if y+1 not in ys]
        for top,bottom in zip(starts,ends):
            if 12 <= bottom-top+1 <= 20:
                if not bars or x-bars[-1][-1][0] > 8:
                    bars.append([])
                bars[-1].append((x,(top+bottom)/2))
    rows = [y for bar in bars for x,y in bar]
    assert len(bars) == 2 and max(rows)-min(rows) <= 2, f"Expected the selected dot's two width handles, found {bars}"
    return round((bars[0][0][0]+bars[1][-1][0])/2), round((min(rows)+max(rows))/2)

def frame(point, **more):
    return {"x": point[0], "y": point[1], **more}

def save(name, data):
    (profile / (name + ".json")).write_text(json.dumps(data))

x,y = selected_dot(Image.open(gallery/"02-sound-field.png").convert("RGB"))
to=(x-102,y+45)
frames = [frame((x,y))]*12 + [frame((x,y),left=True)]*2
for i in range(1,16):
    frames.append(frame((round(x+(to[0]-x)*i/15),round(y+(to[1]-y)*i/15)), left=True))
frames += [frame(to)]*16
save("sound-field", frames)

# The pointer rests on the docked Cue Desk, where 1-9 pick sections. Stage
# Climb, start the one main transport with Space, then queue Rush.
# Its heading is a named label, so aim at that. Names are known from the
# previous frame, so the first frame only opens the view.
def over(**more):
    return {"target": "CUE DESK", **more}
frames = [frame((0,0))] + [over()]*9 + [over(key="2")] + [over()]*10
frames += [over(key="Space")] + [over()]*9
frames += [over(key="4")] + [over()]*80
save("cue-desk",frames)
