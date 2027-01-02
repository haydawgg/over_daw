#!/usr/bin/env bash
# run15.sh BINARY NEW_OUT : the installed app links clips, records two MIDI takes, saves version A and the song
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); bin=$(realpath "$1"); mkdir -p "$2"; out=$(realpath "$2"); p=$(mktemp -d)
mkdir -p $p/{config,data/OverDAW,cache,state,run,pulse}; chmod 700 $p/run $p/pulse
export XDG_CONFIG_HOME=$p/config XDG_DATA_HOME=$p/data XDG_CACHE_HOME=$p/cache XDG_STATE_HOME=$p/state XDG_RUNTIME_DIR=$p/run PULSE_RUNTIME_PATH=$p/pulse PULSE_SERVER=unix:$p/pulse/native ALSA_CONFIG_PATH=$p/alsa.conf JACK_NO_START_SERVER=1
printf '%s\n' "load-module module-native-protocol-unix socket=$p/pulse/native auth-anonymous=1" 'load-module module-null-sink sink_name=s rate=48000 channels=2' > $p/pulse.pa
printf '%s\n' 'pcm.!default { type pulse } ctl.!default { type pulse }' > $ALSA_CONFIG_PATH
pulseaudio -n --file=$p/pulse.pa --daemonize=no --use-pid-file=no --exit-idle-time=-1 > "$out/device.log" 2>&1 & server=$!
trap 'kill $server 2>/dev/null || true' EXIT
for i in {1..80}; do pactl info >/dev/null 2>&1 && break; sleep .1; done
echo '{"audio_setup_complete":true,"count_in_bars":0,"output_backend":"ALSA","output_buffer_size":2048}' > $p/data/OverDAW/settings.json
python3 -I "$here/f15.py" "$out"
OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCENARIO=demo OVERDAW_CAPTURE_SIZE=1280x800 OVERDAW_CAPTURE_SCRIPT="$out/f15.json" timeout 240 "$bin" 2>"$out/log" > /dev/null || { grep -v ALSA "$out/log" | tail -5; exit 1; }
python3 -I - "$out/f15.overdaw.json" <<'X'
import json,sys
p=json.load(open(sys.argv[1])); links=p['phrase_links']; t=p['tracks'][-1]
assert len(links)==1 and len(links[0]['clips'])==3, links
assert len(t['clips'])==1 and len(t['clips'][0]['takes'])==2, t['clips']
assert [v['name'] for v in t['take_versions']['saved']]==['A']
print('Installed app: 3 linked copies, 2 MIDI takes and version A are in the saved song')
X
