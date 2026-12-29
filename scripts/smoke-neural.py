#!/usr/bin/env python3
"""Runs the neural Audio to MIDI check inside a built package.

    python3 scripts/smoke-neural.py --target <triple> --exe-dir <folder with overdaw>

The test program is copied beside the installed app so it looks for ONNX
Runtime and the models exactly where the app does, then removed again.
"""

import argparse
import json
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--target", required=True)
    parser.add_argument("--exe-dir", required=True, type=Path)
    args = parser.parse_args()
    exe_dir = args.exe_dir.resolve()
    if not any((exe_dir / name).is_file() for name in ("overdaw", "overdaw.exe")):
        parser.error(f"no overdaw program in {exe_dir}")
    out = subprocess.run(
        ["cargo", "test", "--locked", "--target", args.target, "-p", "daw-transcribe",
         "--features", "bundled-neural", "--test", "packaged_neural", "--no-run",
         "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8", cwd=ROOT,
    ).stdout
    built = [m["executable"] for m in map(json.loads, out.splitlines())
             if m.get("reason") == "compiler-artifact" and m["target"]["name"] == "packaged_neural"]
    source = Path(built[-1])
    probe = exe_dir / f"overdaw-neural-check{source.suffix}"
    shutil.copy2(source, probe)
    try:
        subprocess.run([str(probe), "--ignored", "--nocapture"], check=True, timeout=300)
    finally:
        probe.unlink()


if __name__ == "__main__":
    main()
