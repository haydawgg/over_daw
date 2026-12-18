#!/usr/bin/env bash
# Linux visual + data smoke test; run in a fresh Xvfb, never a user's display.
set -euo pipefail
bin="$(realpath "$1")"
out="$(realpath -m "$2")"
mkdir -p "$out"
sandbox="$(mktemp -d)"
app=""
finish() {
  if [[ -n "$app" ]]; then kill "$app" 2>/dev/null || :; wait "$app" 2>/dev/null || :; fi
  rm -rf -- "$sandbox"
}
trap finish EXIT
export HOME="$sandbox/home" XDG_RUNTIME_DIR="$sandbox/run" XDG_CONFIG_HOME="$sandbox/config" XDG_DATA_HOME="$sandbox/data" XDG_CACHE_HOME="$sandbox/cache"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$sandbox/shim"
chmod 700 "$XDG_RUNTIME_DIR"
export LIBGL_ALWAYS_SOFTWARE=1 LP_NUM_THREADS=2 WGPU_BACKEND=vulkan
export ALSA_CONFIG_PATH="$sandbox/alsa.conf"
printf '%s\n' 'pcm.!default { type null }' 'ctl.!default { type hw card 0 }' > "$ALSA_CONFIG_PATH"
# Supply only the native picker's return value. File serialization and writing
# below are the application's real button/keyboard, MIDI codec and file path.
export DBUS_SESSION_BUS_ADDRESS="unix:path=$sandbox/no-desktop-bus"
export GROOVE_CHOSEN_PATH="$sandbox/chosen-path"
printf '%s\n' '#!/bin/sh' 'cat "$GROOVE_CHOSEN_PATH"' > "$sandbox/shim/zenity"
chmod +x "$sandbox/shim/zenity"
export PATH="$sandbox/shim:$PATH"

"$bin" --groove-studies >"$out/native.log" 2>&1 & app=$!
win=""
for _ in {1..160}; do
  win="$(xdotool search --onlyvisible --name 'Groove Studies' 2>/dev/null | head -1 || :)"
  [[ -n "$win" ]] && break
  kill -0 "$app" || { cat "$out/native.log"; exit 1; }
  sleep .2
done
[[ -n "$win" ]] || { cat "$out/native.log"; exit 1; }
xdotool windowfocus --sync "$win"
snap() { xdotool mousemove --window "$win" 2 2; sleep .5; import -window "$win" "$out/$1.png"; }
key() { xdotool key --clearmodifiers "$1"; sleep .2; }
save_as() {
  printf '%s' "$out/$1.mid" > "$GROOVE_CHOSEN_PATH"
  key ctrl+e
  for _ in {1..75}; do [[ -s "$out/$1.mid" ]] && return; sleep .12; done
  echo 'No MIDI written by the native app' >&2; cat "$out/native.log"; return 1
}

sleep 1
snap dial; key 2; snap press; key 3; snap bench
# Capture the normal editor separately, with no experimental flag.
OVERDAW_CAPTURE="$sandbox/original.ppm" OVERDAW_CAPTURE_SCENARIO=steps OVERDAW_CAPTURE_SIZE=1060x790 OVERDAW_CAPTURE_SCALE=1 timeout 75 "$bin" >"$out/original.log" 2>&1
convert "$sandbox/original.ppm" "$out/original.png"
xdotool windowfocus --sync "$win"
# The original sounds and the selected seventh hi-hat survive view switches.
save_as base
key 2; key d; key 3; key a; save_as edited
cmp -s "$out/base.mid" "$out/edited.mid" && { echo 'No note changed'; exit 1; }
key ctrl+z; key ctrl+z; save_as undone
cmp "$out/base.mid" "$out/undone.mid"
key p; sleep 1; snap audition
xdotool windowsize --sync "$win" 520 470
key 1; snap compact
xdotool mousemove --window "$win" 200 290 click --repeat 12 5
sleep .4; snap compact-actions
kill "$app"; wait "$app" || :; app=""
sha256sum "$out"/*.mid
