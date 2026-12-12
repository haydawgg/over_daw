#!/usr/bin/env bash
# Linux only. Use private PipeWire, WirePlumber and Pulse sockets with no hardware
# monitors. All audio stays on a temporary stereo null sink and its monitor.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ ${1:-} != --private ]]; then
    if [[ ${1:-} == --settings ]]; then
        cargo test -p daw-ui --bin daw-ui --no-run
        exec dbus-run-session -- bash "$PWD/scripts/virtual-loopback.sh" --private 48000 --settings
    fi
    cargo build --release -p daw-engine --example loopback
    for rate in 48000 44100; do
        dbus-run-session -- bash "$PWD/scripts/virtual-loopback.sh" --private "$rate" "$@"
    done
    exit
fi
rate=$2
shift 2
[[ $rate == 48000 || $rate == 44100 ]]
tmp=$(mktemp -d)
export XDG_RUNTIME_DIR="$tmp" PIPEWIRE_RUNTIME_DIR="$tmp" XDG_CONFIG_HOME="$tmp/config"
export XDG_STATE_HOME="$tmp/state" XDG_CACHE_HOME="$tmp/cache" GIO_USE_VFS=local
unset PIPEWIRE_REMOTE PIPEWIRE_SERVER PULSE_SINK PULSE_SOURCE
export PULSE_SERVER="unix:$tmp/pulse/native"
mkdir -p "$tmp/config/wireplumber/wireplumber.conf.d" "$tmp/config/pipewire/pipewire.conf.d"
cat > "$tmp/config/wireplumber/wireplumber.conf.d/90-overdaw.conf" <<'CONF'
wireplumber.profiles = {
    overdaw = {
        inherits = [ base ]
        metadata.sm-settings = required
        metadata.sm-objects = required
        policy.standard = required
    }
}
CONF
echo "context.properties = { default.clock.rate = $rate default.clock.quantum = 128 default.clock.max-quantum = 256 }" > "$tmp/config/pipewire/pipewire.conf.d/90-test.conf"
pids=()
cleanup() {
    if ((${#pids[@]})); then
        kill "${pids[@]}" 2>/dev/null || true
        wait || true
    fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT
pipewire >"$tmp/pipewire.log" 2>&1 &
pids+=("$!")
for _ in {1..100}; do
    [[ -S $tmp/pipewire-0 ]] && break
    sleep 0.05
done
[[ -S $tmp/pipewire-0 ]] || { cat "$tmp/pipewire.log" >&2; exit 1; }
wireplumber -p overdaw >"$tmp/session.log" 2>&1 &
pids+=("$!")
pipewire-pulse >"$tmp/pulse.log" 2>&1 &
pids+=("$!")
for _ in {1..100}; do
    pactl info >/dev/null 2>&1 && break
    sleep 0.05
done
pactl load-module module-null-sink sink_name=overdaw_test rate="$rate" channels=2 >/dev/null
export PULSE_SOURCE=overdaw_test.monitor PULSE_SINK=overdaw_test
export ALSA_CONFIG_PATH="$tmp/alsa.conf"
echo 'pcm.!default { type pulse } ctl.!default { type pulse }' > "$ALSA_CONFIG_PATH"
for _ in {1..100}; do
    if pactl list short sources | grep -q 'overdaw_test.monitor'; then break; fi
    sleep 0.05
done
pactl list short sources | grep -q 'overdaw_test.monitor'
if [[ ${1:-} == --settings ]]; then
    cargo test -p daw-ui --bin daw-ui loopback_settings_measure_and_apply -- --ignored --nocapture
    exit
fi
for frames in 64 128 256; do
    "${CARGO_TARGET_DIR:-target}/release/examples/loopback" --loopback "$rate" "$frames" "$@"
done
