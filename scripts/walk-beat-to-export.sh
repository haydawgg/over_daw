#!/usr/bin/env bash
# Beat-to-export walk: drive a built desktop binary through Pattern Desk with a
# scripted capture, then check the project it saved and the WAV it exported.
#
#   scripts/walk-beat-to-export.sh target/release/daw-ui /tmp/walk
#
# Needs a display (or run under xvfb-run). Uses a private profile, so your
# settings and recent files are untouched. WALK_SIZE sets the logical window
# size (default 1280x800; 1280x720 is the study's 1080p-at-150% condition).
# WALK_TIMEOUT is the run's limit in seconds (default 180). A window the
# compositor throttles (hidden, behind others, screen locked) can take seconds
# per frame; scripted input keeps its own clock, so only the time grows. On a
# Wayland session whose window is not on screen, run with WAYLAND_DISPLAY= to
# go through Xwayland, or under xvfb-run. The output directory gets
# walk.overdaw.json, walk.wav, walk.mp4 (if ffmpeg is installed) and frames.ppm.
set -euo pipefail
bin=$(realpath "$1"); out=$(realpath -m "$2")
mkdir -p "$out"; rm -f "$out"/walk.overdaw.json "$out"/walk.wav
profile=$(mktemp -d); trap 'rm -rf "$profile"' EXIT
export XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME/OverDAW" "$XDG_CACHE_HOME"
# Skip the first-run audio setup; the export renders offline either way.
printf '%s\n' '{"audio_setup_complete":true}' > "$XDG_DATA_HOME/OverDAW/settings.json"

python3 -I - "$profile/walk.json" "$out" <<'PY'
import json, sys
script, out = sys.argv[1:]
frames = []
def idle(n): frames.extend([{}] * n)
def click(target, **more):
    frames.extend([{"target": target}, {"target": target, "left": True, **more}, {"target": target}])
def key(name, **mods): frames.append({"key": name, **mods}); idle(3)

idle(14)
click("Kick step 2: off")                      # add a hit in the rack
idle(6)
click("Kick step 3: off"); idle(6)              # a stray hit...
key("Z", cmd=True)                             # ...taken back with Undo
click("Full step editor"); idle(8)
key("F7")                                      # focus the step grid (Closed hat, step 7)
key("ArrowRight", alt=True)                    # nudge it 10 ticks late, twice
key("ArrowRight", alt=True)
click("Rack"); idle(6)
click("Playlist"); idle(8)
click("Place copy"); idle(10)                   # a second copy at the destination bar
click("Rack"); idle(6)
click("STEP  /  Step pattern  ·  bar 5"); idle(6)   # pick the copy by its bar
click("Snare step 3: off"); idle(6)             # make the copy different
key("Z", cmd=True)                             # Undo, then Redo, the change
key("Z", cmd=True, shift=True)
key("S", cmd=True, pick=f"{out}/walk.overdaw.json")  # first save opens the picker
idle(6)
key("K", cmd=True)
frames.append({"text": "export audio"}); idle(3)
key("Enter"); idle(6)
click("Export…", pick=f"{out}/walk.wav")
frames.append({"wait": True}); idle(8)
open(script, "w").write(json.dumps(frames))
PY

OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCENARIO=steps OVERDAW_CAPTURE_SIZE="${WALK_SIZE:-1280x800}" \
OVERDAW_CAPTURE_SCRIPT="$profile/walk.json" timeout "${WALK_TIMEOUT:-180}" "$bin" --pattern-desk \
    > "$out/frames.ppm" 2> "$out/stderr.txt" || { tail -20 "$out/stderr.txt"; exit 1; }
if command -v ffmpeg >/dev/null; then
    ffmpeg -nostdin -y -hide_banner -loglevel error -f image2pipe -framerate 12 -vcodec ppm \
        -i "$out/frames.ppm" -an -c:v libx264 -crf 22 -preset veryfast -pix_fmt yuv420p "$out/walk.mp4"
fi

python3 -I - "$out" <<'PY'
import array, json, math, struct, sys
out = sys.argv[1]
fails = []
def check(ok, what):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok: fails.append(what)

project = json.load(open(f"{out}/walk.overdaw.json"))
ppq, bar = 960, 3840  # 4/4
# The steps scenario adds "Drums 2" beside the demo's own drum pattern.
track = next((t for t in project["tracks"] if t["name"] == "Drums 2"), None)
check(track is not None, "the walk's drum track was saved")
clips = sorted((c for c in track["clips"] if c.get("pattern")), key=lambda c: c["start_tick"])
check(len(clips) == 2, f"the beat and its placed copy (found {len(clips)} pattern clips)")
first, copy = clips[0], clips[-1]
check(copy["start_tick"] % bar == 0 and copy["start_tick"] > first["start_tick"],
      f"copy placed on a later bar line (tick {copy['start_tick']})")
def hit(clip, lane, step, bank=0):
    # Saved variations are sparse maps keyed by lane * 64 + step.
    return clip["pattern"]["variations"][bank].get(str(lane * 64 + step))
check(hit(first, 0, 1) is not None, "kick step 2 was added")
check(hit(first, 0, 2) is None, "kick step 3 was undone")
hat = hit(first, 2, 6)
check(hat is not None and hat.get("nudge") == 80, f"closed hat step 7 nudged 60 -> 80 (got {hat and hat.get('nudge')})")
check(hit(copy, 0, 1) is not None, "the copy carries the new kick")
check(hit(copy, 1, 2) is not None, "the copy's own snare (step 3) is back after Undo and Redo")
check(hit(first, 1, 2) is None, "the original kept its snare row")

data = open(f"{out}/walk.wav", "rb").read()
check(data[:4] == b"RIFF" and data[8:12] == b"WAVE", "walk.wav is a RIFF/WAVE file")
i, fmt, samples = 12, None, None
while i + 8 <= len(data):
    cid, size = data[i:i+4], struct.unpack("<I", data[i+4:i+8])[0]
    if cid == b"fmt ": fmt = struct.unpack("<HHIIHH", data[i+8:i+24])
    if cid == b"data": samples = data[i+8:i+8+size]
    i += 8 + size + (size & 1)
tag, channels, rate, _, align, bits = fmt
check((tag, bits) in ((1, 16), (3, 32)), f"PCM16 or float32 ({tag}, {bits} bit)")
pcm = array.array("h" if bits == 16 else "f", samples)
scale = 32768.0 if bits == 16 else 1.0
seconds = len(pcm) / channels / rate
bpm = project["transport"]["bpm"]
copy_start = copy["start_tick"] / ppq * 60 / bpm
copy_end = (copy["start_tick"] + copy["length_ticks"]) / ppq * 60 / bpm
check(seconds >= copy_end, f"export covers the copy ({seconds:.2f} s >= {copy_end:.2f} s)")
def rms(t0, t1):
    a, b = int(t0 * rate) * channels, int(t1 * rate) * channels
    part = pcm[a:b]
    return math.sqrt(sum((x / scale) ** 2 for x in part) / max(1, len(part)))
check(rms(0, seconds) > 0.005, f"the mix is not silent (RMS {rms(0, seconds):.4f})")
check(rms(copy_start, copy_end) > 0.005, f"the copy is audible (RMS {rms(copy_start, copy_end):.4f})")
sys.exit(1 if fails else 0)
PY
