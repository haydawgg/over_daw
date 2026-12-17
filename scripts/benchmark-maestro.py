"""Score short held-out MAESTRO v3 piano excerpts without downloading the archive.
Run from the repository root with python scripts/benchmark-maestro.py [--onnx].
Data and attribution: https://magenta.tensorflow.org/datasets/maestro
Hawthorne et al., Enabling Factorized Piano Music Modeling and Generation
with the MAESTRO Dataset, ICLR 2019. CC BY-NC-SA 4.0. Excerpts are temporary.
"""
import argparse
import csv
import io
import os
import pathlib
import subprocess
import tempfile
import urllib.request
import wave
import zipfile


URL = "https://storage.googleapis.com/magentadata/datasets/maestro/v3.0.0/maestro-v3.0.0.zip"


class RemoteZip(io.RawIOBase):
    def __init__(self, url=URL):
        self.url = url
        self.pos = 0
        self.cache = b""
        self.base = 0
        with self.fetch("0-0") as response:
            self.size = int(response.headers["Content-Range"].split("/")[-1])

    def fetch(self, span):
        req = urllib.request.Request(self.url, headers={"Range": "bytes=" + span})
        response = urllib.request.urlopen(req, timeout=45)
        if response.status != 206:
            response.close()
            raise RuntimeError("Archive server did not honor the byte range")
        return response

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        self.pos = (0, self.pos, self.size)[whence] + offset
        return self.pos

    def read(self, n=-1):
        size = self.size - self.pos
        n = size if n < 0 else min(n, size)
        if n <= 0:
            return b""
        if n > 8 * 1024**2:
            raise ValueError("Unexpectedly large archive read")
        start = self.pos - self.base
        if start < 0 or start+n > len(self.cache):
            end = min(self.size, self.pos + max(n, 1024**2))
            with self.fetch(f"{self.pos}-{end-1}") as response:
                self.cache = response.read(end-self.pos)
            self.base = self.pos
            start = 0
        self.pos += n
        return self.cache[start:start+n]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--onnx", action="store_true")
    parser.add_argument("--count", type=int, default=3)
    args = parser.parse_args()
    prefix = "maestro-v3.0.0/"
    with zipfile.ZipFile(RemoteZip()) as archive, tempfile.TemporaryDirectory() as tmp:
        meta = archive.read(prefix+"maestro-v3.0.0.csv").decode()
        rows = [row for row in csv.DictReader(io.StringIO(meta)) if row["split"] == "test"]
        for row in rows[:args.count]:
            print(row["audio_filename"], flush=True)
            midi = pathlib.Path(tmp)/"reference.mid"
            audio = pathlib.Path(tmp)/"excerpt.wav"
            midi.write_bytes(archive.read(prefix+row["midi_filename"]))
            with archive.open(prefix+row["audio_filename"]) as stream:
                with wave.open(stream, "rb") as src, wave.open(str(audio), "wb") as dst:
                    dst.setparams(src.getparams())
                    dst.writeframes(src.readframes(15*src.getframerate()))
            cmd = ["cargo", "test", "--locked", "-p", "daw-transcribe", "--test", "transcription_accuracy"]
            if args.onnx:
                cmd.extend(["--features", "onnx"])
            subprocess.run(cmd + ["paired_recording", "--", "--ignored", "--nocapture"],
                           env=dict(os.environ, OVERDAW_AUDIO=str(audio), OVERDAW_MIDI=str(midi)), check=True)


if __name__ == "__main__":
    main()
