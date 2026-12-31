#!/usr/bin/env python3
"""Print the threads of every crash report macOS wrote for this build.

A test binary that dies from a signal prints nothing about where. macOS writes
a report a little later, and it is lost with the CI machine unless it is shown.
"""

import json
import sys
import time
from pathlib import Path

REPORTS = Path.home() / "Library/Logs/DiagnosticReports"
OURS = ("daw", "overdaw")
MAX_FRAMES = 60


def reports():
    return sorted(p for p in REPORTS.glob("*.ips") if p.name.startswith(OURS))


def show(path):
    # The first line is a header; the rest is one JSON document.
    body = json.loads(path.read_text(errors="replace").split("\n", 1)[1])
    images = body.get("usedImages", [])
    print(f"== {path.name}")
    print("exception:", json.dumps(body.get("exception")))
    print("termination:", json.dumps(body.get("termination")))
    for number, thread in enumerate(body.get("threads", [])):
        name = thread.get("name") or thread.get("queue") or "unnamed"
        print(f"thread {number} {name}{' CRASHED' if thread.get('triggered') else ''}")
        for frame in thread.get("frames", [])[:MAX_FRAMES]:
            index = frame.get("imageIndex", -1)
            image = images[index].get("name", "?") if 0 <= index < len(images) else "?"
            symbol = frame.get("symbol") or hex(frame.get("imageOffset", 0))
            source = frame.get("sourceFile")
            where = f" ({source}:{frame.get('sourceLine')})" if source else ""
            print(f"    {image}: {symbol}{where}")


def main():
    wait = float(sys.argv[1]) if len(sys.argv) > 1 else 60.0
    end = time.monotonic() + wait
    while not reports() and time.monotonic() < end:
        time.sleep(5)
    found = reports()
    if not found:
        print("No crash report: the failure was not a crash.")
    for path in found:
        try:
            show(path)
        except (ValueError, IndexError, OSError) as error:
            print(f"== {path.name}: unreadable ({error})")
            print(path.read_text(errors="replace")[:20_000])


if __name__ == "__main__":
    main()
