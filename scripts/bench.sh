#!/usr/bin/env bash
# One entry point for OverDAW's device-free benchmarks, for a before/after
# report ahead of a release. Runs the engine and MIDI benchmarks in release
# mode and writes their output, with the commit and machine, to one folder:
#
#   scripts/bench.sh            # quick pass (a few minutes)
#   scripts/bench.sh --full     # longer session_bench run
#   OUT=/tmp/bench scripts/bench.sh
#
# Compare two runs with `diff -u` on the folders' summary.txt files. The
# timings are machine-dependent: compare runs from the same machine only.
# perf_probe also prints an output hash, so a speed change can be checked
# for bit-identical sound.
set -euo pipefail

cd "$(dirname "$0")/.."
mode="${1:-}"
case "$mode" in
  "" | --full) ;;
  *) echo "usage: scripts/bench.sh [--full]" >&2; exit 2 ;;
esac

commit="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
out="${OUT:-target/bench/$(date +%Y-%m-%d)-$commit}"
mkdir -p "$out"
summary="$out/summary.txt"
{
  echo "commit: $commit"
  echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "machine: $(uname -srm)"
  echo "cpus: $(getconf _NPROCESSORS_ONLN 2>/dev/null || echo unknown)"
} > "$summary"

run() {
  local name="$1"
  shift
  echo "== $name" | tee -a "$summary"
  cargo run --locked --release --quiet "$@" 2>&1 | tee "$out/$name.txt" | tee -a "$summary"
}

run midi_prepare_dense -p daw-core --example midi_prepare_bench -- dense 25
for scenario in dry fx midi audio stopped; do
  run "perf_probe_$scenario" -p daw-engine --example perf_probe -- "$scenario" 64 128
done
run perf_probe_rate_mismatch -p daw-engine --example perf_probe -- audio 64 128 48000 44100
if [ "$mode" = "--full" ]; then
  run session_bench_full -p daw-engine --example session_bench -- --full
else
  run session_bench -p daw-engine --example session_bench
fi

echo "Report: $summary"
