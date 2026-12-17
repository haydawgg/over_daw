#!/usr/bin/env python3
"""Measure the real device-free export worker and verify identical artifacts.

Build baseline and candidate with the same profile, then run:
    python3 scripts/bench-stem-worker.py /path/to/old/daw-ui /path/to/new/daw-ui
No web, system audio device, external media, or plug-ins are needed.
"""

import argparse
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
import wave


SAMPLE_RATE = 48_000
TICKS_PER_SEC = 1_920  # 960 PPQ at 120 BPM
CASES = {
    "short": (32, 480, "Wav", True),    # 32 x 250 ms tagged PCM16 stems
    "phrase": (16, 3840, "Flac24", True),  # 16 x 2 s tagged FLAC stems
    "mix": (16, 3840, "Wav", False),   # one tagged master WAV, same tracks
}


def fixture(count, ticks):
    tracks = []
    for index in range(count):
        track_id = index * 10 + 1
        tracks.append({
            "id": track_id,
            "name": f"Part {index + 1}",
            "volume": 0.4,
            "pan": ((index % 5) - 2) / 5,
            "muted": False,
            "solo": False,
            "patch": {
                "waveform": "Sine",
                "adsr": {
                    "attack_secs": 0.004,
                    "decay_secs": 0.024,
                    "sustain_level": 0.75,
                    "release_secs": 0.020,
                },
                "gain": 0.25,
            },
            "clips": [{
                "id": track_id + 1,
                "name": "Cue",
                "start_tick": 0,
                "length_ticks": ticks,
                "notes": [{
                    "id": track_id + 2,
                    "pitch": 48 + index % 24,
                    "velocity": 95,
                    "start_tick": 0,
                    "duration_ticks": ticks * 3 // 4,
                }],
            }],
        })
    return {
        "name": "Synthetic export worker benchmark",
        "format_version": 5,
        "next_id": count * 10 + 10,
        "transport": {
            "playing": False,
            "bpm": 120.0,
            "playhead_tick": 0,
            "loop_region": {"enabled": False, "start_tick": 0, "end_tick": ticks},
            "time_signature": {"numerator": 4, "denominator": 4},
        },
        "tracks": tracks,
    }


def run(binary, count, ticks, container, stems, check_final_progress):
    with tempfile.TemporaryDirectory(prefix="overdaw-stem-bench-") as tmp:
        directory = Path(tmp)
        suffix = "wav" if container == "Wav" else "flac"
        names = [
            directory / f"part-{i+1:03d}.{suffix}"
            for i in range(count if stems else 1)
        ]
        job_path = directory / "job.json"
        output_path = directory / "report.json"
        progress_path = directory / "progress"
        job_path.write_text(json.dumps({
            "project": fixture(count, ticks),
            "path": str(names[0]),
            "origin": None,
            "config": {
                "sample_rate": SAMPLE_RATE,
                "format": "Pcm16",
                "range": "FullSong",
                "tail_secs": 0.0,
                "dither": True,
                "container": {"Wav": "Pcm16"} if container == "Wav" else container,
            },
            "overwrite": False,
            "allow_missing_media": False,
            "stems": [[10 * i + 1, str(name)] for i, name in enumerate(names)] if stems else None,
            "metadata": {"title": "Benchmark cue", "artist": "Synthetic", "album": "OverDAW QA"},
        }), encoding="utf-8")
        start = time.perf_counter_ns()
        proc = subprocess.run(
            [binary, "--render-wav", job_path, output_path, progress_path],
            capture_output=True, timeout=90, check=True,
        )
        elapsed = (time.perf_counter_ns() - start) / 1_000_000
        report = json.loads(output_path.read_text(encoding="utf-8"))
        summary = report.get("Finished")
        frames = int(ticks * SAMPLE_RATE / TICKS_PER_SEC)
        if not summary or summary["frames_written"] != frames * len(names):
            raise RuntimeError(f"Export length mismatch: {report}; {proc.stderr!r}")
        if summary["peak_amplitude"] <= 0.01:
            raise RuntimeError(f"Unexpected silence: {summary}")
        if check_final_progress:
            written, total, rendered = map(int, progress_path.read_text().split("/"))
            expected = frames * len(names)
            if written != expected or total != expected or rendered < expected:
                raise RuntimeError(f"Incomplete final progress: {(written, total, rendered)}")
        if list(directory.glob(".*")):
            raise RuntimeError("Export left staging/backup files")
        fingerprint = hashlib.sha256()
        for name in names:
            data = name.read_bytes()
            if container == "Wav":
                with wave.open(str(name), "rb") as wav:
                    assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate(),
                            wav.getnframes()) == (2, 2, SAMPLE_RATE, frames)
            assert b"Benchmark cue" in data and b"OverDAW QA" in data
            fingerprint.update(hashlib.sha256(data).digest())
        return elapsed, fingerprint.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=lambda p: Path(p).resolve())
    parser.add_argument("candidate", type=lambda p: Path(p).resolve(), nargs="?")
    parser.add_argument("--repetitions", type=int, default=7)
    parser.add_argument("--case", choices=CASES, action="append")
    args = parser.parse_args()
    if args.repetitions < 1:
        parser.error("--repetitions must be at least 1")
    binaries = [("baseline", args.baseline)]
    if args.candidate is not None:
        binaries.append(("candidate", args.candidate))
    for name in args.case or CASES:
        case = CASES[name]
        durations = {key: [] for key, _ in binaries}
        fingerprints = set()
        # Warm both binaries, then alternate AB/BA to reduce order bias.
        for i in range(args.repetitions + 1):
            for key, binary in binaries if i % 2 == 0 else reversed(binaries):
                duration, digest = run(binary, *case, check_final_progress=key == "candidate")
                fingerprints.add(digest)
                if i:
                    durations[key].append(duration)
        if len(fingerprints) != 1:
            raise RuntimeError(f"Output bytes differ across runs: {name}: {fingerprints}")
        print(f"{name}: bit-identical audio files and tags, sha256={fingerprints.pop()}")
        medians = {}
        for key, samples in durations.items():
            ordered = sorted(samples)
            p95 = ordered[math.ceil(0.95 * len(ordered)) - 1]
            medians[key] = statistics.median(samples)
            print(f"  {key}: median {medians[key]:.1f} ms, p95 {p95:.1f} ms; "
                  f"runs {[round(s, 1) for s in samples]}")
        if "candidate" in medians:
            print(f"  {medians['baseline'] / medians['candidate']:.2f}x median wall-time ratio")


if __name__ == "__main__":
    main()
