#!/usr/bin/env bash
# Run inside a private Xvfb display. No real audio device, project or user settings.
set -euo pipefail
bin=$(realpath "$1"); out=$(realpath -m "$2")
mkdir -p "$out"
profile=$(mktemp -d)
export XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache" XDG_RUNTIME_DIR="$profile/run"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
# The bare ALSA null PCM runs as fast as the CPU and invents enormous DSP/xrun
# values. A virtual Pulse sink paces the actual engine against an audio clock.
pulseaudio --start --exit-idle-time=-1 --log-target=file:"$profile/pulse.log"
pactl load-module module-null-sink sink_name=OverDAWPreview rate=48000 channels=2
pactl set-default-sink OverDAWPreview
printf 'pcm.!default { type pulse }\nctl.!default { type pulse }\n' > "$profile/alsa.conf"
# Framebuffer readback contends for CPU on shared software runners. Give the
# isolated review device headroom; never change a user's audio preferences.
mkdir -p "$XDG_DATA_HOME/OverDAW"
printf '{"output_sample_rate":48000,"output_buffer_size":4096}\n' > "$XDG_DATA_HOME/OverDAW/settings.json"
export PULSE_LATENCY_MSEC=120
export ALSA_CONFIG_PATH="$profile/alsa.conf" LIBGL_ALWAYS_SOFTWARE=1 WGPU_BACKEND=vulkan LP_NUM_THREADS=2
export OVERDAW_CAPTURE_PROJECT="$(realpath docs/live-views/glass-transit.overdaw.json)"
for spec in '01-arrangement live-baseline 1100x760 1' '02-sound-field sound-field 1100x760 1' '03-cue-desk cue-desk 1100x760 1' '04-compact-field sound-field 960x630 1.6' '05-compact-desk cue-desk 960x630 1.6'; do
    read -r name scenario size scale <<<"$spec"
    OVERDAW_CAPTURE="$profile/$name.ppm" OVERDAW_CAPTURE_SCENARIO="$scenario" OVERDAW_CAPTURE_SIZE="$size" OVERDAW_CAPTURE_SCALE="$scale" timeout 90 "$bin"
    convert "$profile/$name.ppm" "$out/$name.png"
    identify "$out/$name.png"
done

# Silent native-frame motion proof, not a mock animation or real-time timing benchmark.
python3 scripts/live-view-rehearsal.py "$out" "$profile"
for mode in sound-field cue-desk; do
    OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCENARIO="$mode" OVERDAW_CAPTURE_SIZE=1100x760 OVERDAW_CAPTURE_SCALE=1 OVERDAW_CAPTURE_SCRIPT="$profile/$mode.json" timeout 100 "$bin" \
        | ffmpeg -nostdin -hide_banner -loglevel error -f image2pipe -framerate 12 -vcodec ppm -i - -an -c:v libx264 -crf 22 -preset veryfast -pix_fmt yuv420p "$profile/$mode.mp4"
done
printf "file '%s/sound-field.mp4'\nfile '%s/cue-desk.mp4'\n" "$profile" "$profile" > "$profile/clips.txt"
ffmpeg -nostdin -hide_banner -loglevel error -f concat -safe 0 -i "$profile/clips.txt" -c copy -movflags +faststart "$out/06-native-walkthrough.mp4"
ffmpeg -nostdin -hide_banner -loglevel error -i "$out/06-native-walkthrough.mp4" -f null -
