"""Prepare or score a blind, RMS-matched comparison of two revise runs."""

import argparse
import array
import csv
import json
import math
import random
import sys
import wave
from collections import Counter
from pathlib import Path


def read_pcm(path):
    with wave.open(str(path), "rb") as wav:
        if wav.getsampwidth() != 2 or wav.getnchannels() != 2:
            raise ValueError(f"Expected stereo PCM16 in {path}")
        samples = array.array("h", wav.readframes(wav.getnframes()))
        if sys.byteorder != "little":
            samples.byteswap()
        return wav.getframerate(), samples


def trials(root):
    summary = json.loads((root / "summary.json").read_text(encoding="utf-8"))
    return {r["seed"]: root / f"run-{i}" for i, r in enumerate(summary["results"], 1)
            if r["passed"] and not r.get("agent_error")}


def prepare(baseline, candidate, out):
    left, right = trials(baseline), trials(candidate)
    seeds = sorted(left.keys() & right.keys())
    if not seeds:
        raise ValueError("No shared successful seeds")
    out.mkdir(parents=True, exist_ok=False)
    listen = out / "listen"
    listen.mkdir()
    key = {}
    with (listen / "votes.csv").open("x", newline="", encoding="utf-8") as f:
        votes = csv.writer(f)
        votes.writerow(["trial", "pick", "what improved or was lost", "would keep"])
        for index, seed in enumerate(seeds, 1):
            a, b = left[seed], right[seed]
            rate, original = read_pcm(a / "original.wav")
            if (rate, original) != read_pcm(b / "original.wav"):
                raise ValueError(f"Different source renders for seed {seed}")
            sources = {"original": original}
            for name, folder in (("baseline", a), ("candidate", b)):
                hz, audio = read_pcm(folder / "revision.wav")
                if hz != rate or len(audio) != len(original):
                    raise ValueError("Different sample rates or durations")
                sources[name] = audio
            rms = {n: math.sqrt(sum(x*x for x in s) / len(s)) for n, s in sources.items()}
            target = min(rms.values())
            if not target:
                raise ValueError("A silent render cannot be level matched")
            labels = list(sources)
            random.SystemRandom().shuffle(labels)
            trial = f"trial-{index:03d}"
            key[trial] = {"seed": seed, "labels": dict(zip("ABC", labels))}
            for letter, name in key[trial]["labels"].items():
                gain = target / rms[name]
                pcm = array.array("h", (round(v*gain) for v in sources[name]))
                if sys.byteorder != "little":
                    pcm.byteswap()
                with wave.open(str(listen / f"{trial}-{letter}.wav"), "wb") as wav:
                    wav.setparams((2, 2, rate, 0, "NONE", ""))
                    wav.writeframes(pcm.tobytes())
            votes.writerow([trial, "", "", ""])
    (out / "key.json").write_text(json.dumps(key, indent=2), encoding="utf-8")
    print(f"{len(seeds)} matched trials. Share only {listen}. Pick A, B, C or tie.")


def score(root):
    key = json.loads((root / "key.json").read_text(encoding="utf-8"))
    counts = Counter()
    with (root / "listen" / "votes.csv").open(encoding="utf-8-sig", newline="") as f:
        for row in csv.DictReader(f):
            entry = key.pop(row["trial"])
            pick = row["pick"].strip().upper()
            if not pick:
                counts["unrated"] += 1
            else:
                counts["tie" if pick == "TIE" else entry["labels"][pick]] += 1
    counts["unrated"] += len(key)
    print(json.dumps(counts, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    generate = commands.add_parser("prepare")
    for arg in ("baseline", "candidate", "out"):
        generate.add_argument(arg, type=Path)
    commands.add_parser("score").add_argument("out", type=Path)
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.baseline, args.candidate, args.out)
    else:
        score(args.out)
