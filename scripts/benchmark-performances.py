"""Reproducible real-recording tests. See docs/AUDIO_TO_MIDI.md for dataset links and usage terms.
Only selected archive ranges are requested. Nothing is uploaded.
"""
import argparse
import csv
import io
import json
import math
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import urllib.request
import wave
import zipfile

RemoteZip = runpy.run_path(str(Path(__file__).with_name("benchmark-maestro.py")))["RemoteZip"]
ZEN = "https://zenodo.org/records/"
URMP = "https://huggingface.co/datasets/Eredis02/URMP/resolve/58177a0f0f816e621b3d5d304c5fd1a03c035a86/01_Jupiter_vn_vc/"


def excerpt(stream, path, seconds):
    with wave.open(stream, "rb") as src, wave.open(str(path), "wb") as dst:
        dst.setparams(src.getparams())
        dst.writeframes(src.readframes(seconds * src.getframerate()))


def annotations(path, notes):
    with path.open("w", newline="") as stream:
        writer = csv.writer(stream)
        writer.writerow(["start", "end", "pitch"])
        writer.writerows(sorted(notes))


def prepare(folder, only=None):
    if only in (None, "guitar"):
        with zipfile.ZipFile(RemoteZip(ZEN+"3371780/files/annotation.zip")) as labels, \
             zipfile.ZipFile(RemoteZip(ZEN+"3371780/files/audio_mono-mic.zip")) as wavs:
            for key in ["03_SS1-100-C#_comp", "04_Jazz2-110-Bb_solo"]:
                print(key, flush=True)
                data = json.loads(labels.read(key+".jams"))
                annotations(folder/(key+".csv"), (
                    (n["time"], n["time"]+n["duration"], round(n["value"]))
                    for a in data["annotations"] if a["namespace"] == "note_midi"
                    for n in a["data"]))
                with wavs.open(key+"_mic.wav") as stream:
                    excerpt(stream, folder/(key+".wav"), 20)
    if only in (None, "melody"):
        with zipfile.ZipFile(RemoteZip(ZEN+"4785016/files/CSD.zip")) as archive:
            for key in ["en001a", "en007a"]:
                print(key, flush=True)
                (folder/(key+".csv")).write_bytes(archive.read(f"CSD/english/csv/{key}.csv"))
                with archive.open(f"CSD/english/wav/{key}.wav") as stream:
                    excerpt(stream, folder/(key+".wav"), 20)
    if only not in (None, "song"):
        return
    print("Jupiter", flush=True)
    notes = []
    for instrument in ["1_vn", "2_vc"]:
        with urllib.request.urlopen(URMP+f"Notes_{instrument}_01_Jupiter.txt", timeout=45) as response:
            for line in response:
                if line.strip():
                    start, hz, duration = map(float, line.split())
                    notes.append((start, start+duration, round(69+12*math.log2(hz/440))))
    annotations(folder/"Jupiter.csv", notes)
    with urllib.request.urlopen(URMP+"AuMix_01_Jupiter_vn_vc.wav", timeout=60) as response:
        excerpt(io.BytesIO(response.read(64*1024*1024)), folder/"Jupiter.wav", 300)


def run(folder, args):
    for audio in sorted(folder.glob("*.wav")):
        key = audio.stem
        mode = "song" if key == "Jupiter" else "melody" if key.startswith("en") else "guitar"
        if args.only and mode != args.only:
            continue
        cmd = ["cargo", "test", "--locked", "-p", "daw-transcribe", "--test", "transcription_accuracy"]
        if args.onnx:
            cmd += ["--features", "onnx"]
        subprocess.run(cmd+["labelled_recording", "--", "--ignored", "--nocapture"],
                       env=dict(os.environ, OVERDAW_AUDIO=str(audio), OVERDAW_REF=str(audio.with_suffix(".csv")),
                                OVERDAW_MODE=mode, OVERDAW_COMPARE="1"), check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--onnx", action="store_true")
    parser.add_argument("--only", choices=["song", "melody", "guitar"])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        prepare(Path(folder), args.only)
        run(Path(folder), args)
