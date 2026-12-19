#!/usr/bin/env bash
# Native desktop walkthrough, with only a private virtual audio device.
# scripts/walk-beat-to-export.sh target/debug/daw-ui NEW_OUTPUT_DIRECTORY
# Linux: run under a display or xvfb-run; see docs/qa/recorded-lead-gate.md.
set -euo pipefail
bin=$(realpath "${1:?path to a built daw-ui}"); out=$(realpath -m "${2:?path for a NEW output directory}")
here=$(cd "$(dirname "$0")/beat_walk" && pwd)
for tool in python3 ffmpeg pulseaudio pactl parec timeout; do command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 2; }; done
[[ -x $bin ]] || { echo "Missing executable: $bin" >&2; exit 2; }
# No deletion/overwriting of a previous walk, even on a failed rerun.
mkdir -p "$(dirname "$out")"; mkdir "$out"; mkdir "$out/stems"
profile=$(mktemp -d); server=; monitor=
cleanup() {
    if [[ -n $monitor ]]; then kill "$monitor" 2>/dev/null || true; wait "$monitor" 2>/dev/null || true; fi
    if [[ -n $server ]]; then kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; fi
    rm -rf -- "$profile"
}
trap cleanup EXIT
export XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache" XDG_STATE_HOME="$profile/state"
# Keep any caller-owned display socket address but never use the session's audio server.
if [[ ${WAYLAND_DISPLAY:-} != /* && -n ${WAYLAND_DISPLAY:-} && -n ${XDG_RUNTIME_DIR:-} ]]; then export WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"; fi
export XDG_RUNTIME_DIR="$profile/run" PULSE_RUNTIME_PATH="$profile/pulse"
export PULSE_SERVER="unix:$profile/pulse/native" PULSE_SINK=beat_gate PULSE_SOURCE=beat_gate.monitor
export ALSA_CONFIG_PATH="$profile/alsa.conf" JACK_NO_START_SERVER=1
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME/OverDAW" "$XDG_CACHE_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR" "$PULSE_RUNTIME_PATH"
chmod 700 "$profile" "$XDG_RUNTIME_DIR" "$PULSE_RUNTIME_PATH"
# No udev detection, physical device or network socket. A private config also
# prevents ALSA fallback to a real sound card. The only input is our own output.
cat >"$profile/pulse.pa" <<EOF
load-module module-native-protocol-unix socket=$profile/pulse/native auth-anonymous=1
load-module module-null-sink sink_name=beat_gate rate=48000 channels=2
set-default-sink beat_gate
set-default-source beat_gate.monitor
EOF
printf '%s\n' 'pcm.!default { type pulse } ctl.!default { type pulse }' > "$ALSA_CONFIG_PATH"
pulseaudio -n --file="$profile/pulse.pa" --daemonize=no --use-pid-file=no --exit-idle-time=-1 --log-target=stderr >"$out/device.log" 2>&1 & server=$!
for i in {1..80}; do [[ -S "$profile/pulse/native" ]] && pactl info >/dev/null 2>&1 && break; sleep .1; done
[[ "$(pactl list short sources | cut -f2)" == beat_gate.monitor ]] || { echo 'Expected only the private null monitor' >&2; exit 1; }
printf '%s\n' '{"audio_setup_complete":true,"count_in_bars":0,"output_backend":"ALSA","output_buffer_size":2048}' > "$XDG_DATA_HOME/OverDAW/settings.json"
python3 -I "$here/frames.py" "$out" "$profile"
capture() {
    local name=$1 scene=$2; shift 2
    OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCENARIO="$scene" OVERDAW_CAPTURE_SIZE="${WALK_SIZE:-1280x800}" OVERDAW_CAPTURE_SCRIPT="$profile/$name.json" \
        timeout "${WALK_TIMEOUT:-180}" "$bin" "$@" 2>"$out/$name.log" |
        ffmpeg -nostdin -hide_banner -loglevel error -f image2pipe -framerate 12 -vcodec ppm -i - -an -c:v libx264 -threads 2 -crf 23 -preset veryfast -pix_fmt yuv420p -movflags +faststart "$out/$name.mp4" ||
            { tail -30 "$out/$name.log" >&2; return 1; }
}
capture record steps --pattern-desk
[[ -s $out/walk.overdaw.json ]] || { echo 'Save before quit did not complete' >&2; exit 1; }
parec --device=beat_gate.monitor --raw --format=s16le --rate=12000 --channels=1 > "$out/playback.s16le" & monitor=$!
capture mix empty
kill "$monitor"; wait "$monitor" || true; monitor=
capture stems empty
python3 -I "$here/verify.py" "$out" | tee "$out/checks.txt"
