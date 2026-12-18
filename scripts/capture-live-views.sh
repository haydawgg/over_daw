#!/usr/bin/env bash
# Run inside a private Xvfb display. No real audio device, project or user settings.
set -euo pipefail
bin=$(realpath "$1"); out=$(realpath -m "$2")
mkdir -p "$out"
profile=$(mktemp -d)
export XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache" XDG_RUNTIME_DIR="$profile/run"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
printf 'pcm.!default { type null }\nctl.!default { type hw card 0 }\n' > "$profile/alsa.conf"
export ALSA_CONFIG_PATH="$profile/alsa.conf" LIBGL_ALWAYS_SOFTWARE=1 WGPU_BACKEND=vulkan LP_NUM_THREADS=2
export OVERDAW_CAPTURE_PROJECT="$(realpath docs/live-views/glass-transit.overdaw.json)"
for spec in '01-arrangement live-baseline 1100x760 1' '02-sound-field sound-field 1100x760 1' '03-cue-desk cue-desk 1100x760 1' '04-compact-field sound-field 960x630 1.6' '05-compact-desk cue-desk 960x630 1.6'; do
    read -r name scenario size scale <<<"$spec"
    OVERDAW_CAPTURE="$profile/$name.ppm" OVERDAW_CAPTURE_SCENARIO="$scenario" OVERDAW_CAPTURE_SIZE="$size" OVERDAW_CAPTURE_SCALE="$scale" timeout 90 "$bin"
    convert "$profile/$name.ppm" "$out/$name.png"
    identify "$out/$name.png"
done
