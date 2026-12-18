#!/usr/bin/env bash
# Pass a built desktop binary and an empty output directory; use a private Xvfb display.
set -euo pipefail
bin=$(realpath "$1"); out=$(realpath -m "$2")
mkdir -p "$out"; profile=$(mktemp -d)
export XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache" XDG_RUNTIME_DIR="$profile/run"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
# Isolate the audio connection too: ALSA's Pulse compatibility shim can report
# snd_pcm_avail_delay EIO during GPU frame readbacks on hosted runners.
export JACK_NO_START_SERVER=1
jackd --no-realtime -d dummy -r 48000 -p 2048 >"$profile/jack.log" 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
python3 - <<'PYJACK'
import ctypes as c,time
j=c.CDLL("libjack.so.0")
j.jack_client_open.argtypes=[c.c_char_p,c.c_int,c.POINTER(c.c_uint)]
j.jack_client_open.restype=c.c_void_p
j.jack_get_sample_rate.argtypes=j.jack_get_buffer_size.argtypes=j.jack_client_close.argtypes=[c.c_void_p]
for attempt in range(40):
    status=c.c_uint()
    handle=j.jack_client_open(b"overdaw-preview-ready",1,c.byref(status))
    if handle: break
    time.sleep(0.25)
else: raise SystemExit("virtual JACK server did not become ready")
assert (j.jack_get_sample_rate(handle),j.jack_get_buffer_size(handle))==(48000,2048)
j.jack_client_close(handle)
PYJACK
mkdir -p "$XDG_DATA_HOME/OverDAW"
printf '%s\n' '{"audio_setup_complete":true,"output_backend":"JACK","output_sample_rate":48000,"output_buffer_size":2048}' > "$XDG_DATA_HOME/OverDAW/settings.json"
export LIBGL_ALWAYS_SOFTWARE=1 WGPU_BACKEND=vulkan LP_NUM_THREADS=2
export OVERDAW_CAPTURE_SCENARIO=steps
for spec in '01-classic classic 1280x800 1' '02-rack rack 1280x800 1' '03-playlist playlist 1280x800 1' '04-mixer mixer 1280x800 1' '05-compact-classic classic 960x640 1.5' '06-compact-rack rack 960x640 1.5'; do
    read -r name view size scale <<<"$spec"
    args=(); if [[ $view != classic ]]; then args=(--pattern-desk); fi
    OVERDAW_CAPTURE="$profile/$name.ppm" OVERDAW_CAPTURE_SIZE="$size" OVERDAW_CAPTURE_SCALE="$scale" OVERDAW_CAPTURE_DESK_VIEW="$view" timeout 90 "$bin" "${args[@]}"
    convert "$profile/$name.ppm" "$out/$name.png"
    identify "$out/$name.png"
done
python3 - "$profile/input.json" <<'PY'
import json,sys
frames=[]
def idle(n): frames.extend([{"x":16,"y":16}]*n)
def click(target):
    frames.extend([{"target":target},{"target":target,"left":True},{"target":target}])
idle(14); click("Kick step 2: off"); idle(10); click("Playlist"); idle(10); click("Place copy"); idle(14); click("Clip editor"); idle(10); click("Mixer"); idle(15); click("Rack"); idle(10)
open(sys.argv[1],"w").write(json.dumps(frames))
PY
OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SIZE=1280x800 OVERDAW_CAPTURE_SCALE=1 OVERDAW_CAPTURE_SCRIPT="$profile/input.json" timeout 140 "$bin" --pattern-desk |
    ffmpeg -nostdin -y -hide_banner -loglevel error -f image2pipe -framerate 12 -vcodec ppm -i - -an -c:v libx264 -crf 19 -preset veryfast -pix_fmt yuv420p -movflags +faststart "$out/07-workflow.mp4"
ffmpeg -nostdin -hide_banner -loglevel error -i "$out/07-workflow.mp4" -f null -
