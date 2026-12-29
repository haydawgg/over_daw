#!/usr/bin/env python3
"""Compose three original scores via public Co-Producer tools; close, reopen and null-test.
Usage: python3 scripts/coproducer-song-gate.py target/debug/overdaw-beat-eval NEW_DIR
Uses only Python's standard library and the local overDAW binary. No model/API calls.
"""
import argparse
import array
import contextlib
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys
import wave

# Independent, deliberately non-identical meters, arrangements and note gates.
SCORES = (
    ("Fog Index", 103, "4/4", (45, 50, 43, 48), (7, 14, 9, 5, 12, 4)),
    ("Five Lamps", 119, "5/4", (41, 48, 46, 43), (14, 7, 3, 10, 5, 15)),
    ("Apricot Relay", 88, "6/8", (52, 47, 50, 45), (5, 12, 4, 9, 14, 7)),
)


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


@contextlib.contextmanager
def session(executable, project):
    # --project with no --start on an existing path opens rather than replaces.
    with subprocess.Popen(
        [str(executable), "serve", "--project", str(project)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    ) as proc:
        seq = 0

        def rpc(method, params):
            nonlocal seq
            seq += 1
            proc.stdin.write(json.dumps(dict(jsonrpc="2.0", id=seq, method=method, params=params)) + "\n")
            proc.stdin.flush()
            reply = json.loads(proc.stdout.readline())
            check(reply.get("id") == seq and "error" not in reply, f"{method}: {reply}")
            return reply["result"]

        def call(tool, args=None):
            r = rpc("tools/call", {"name": tool, "arguments": args or {}})
            check(not r.get("isError"), f"{tool}: {r['content'][0]['text']}")
            return json.loads(r["content"][0]["text"])

        try:
            rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                               "clientInfo": {"name": "song-roundtrip-gate", "version": "1"}})
            yield call
        finally:
            proc.stdin.close()
            try:
                check(proc.wait(timeout=15) == 0, "Co-Producer exited unsuccessfully")
            except subprocess.TimeoutExpired:
                proc.kill()
                raise


def build_song(call, score):
    title, bpm, sig, roots, contour = score
    num, den = map(int, sig.split("/"))
    ticks = num * 3840 // den
    tracks = call("get_session_overview")["tracks"]
    check(len(tracks) == 1 and not tracks[0].get("midi_clips") and not tracks[0].get("audio_clips"),
          "Refusing to write into a non-empty project")
    first = tracks[0]["id"]

    def action(tool, **kwargs):
        return {"tool": tool, "args": kwargs}

    actions = [
        action("set_tempo_meter_loop", bpm=bpm, time_signature=sig, loop_enabled=False, loop_bars=8),
        action("set_track_mix", track=first, name="Low wood", volume=.68, pan=-.05),
        action("set_synth_patch", track=first, waveform="sine", gain=.42, attack_secs=.008,
               decay_secs=.12, sustain_level=.74, release_secs=.045),
        action("create_track", name="Window keys", plugin="fm-keys", preset="Warm Tine",
               volume=.52, pan=-.21),
        action("create_track", name="Answer bell", plugin="fm-keys", preset="Glass Bell",
               volume=.31, pan=.24),
    ]

    def clip(track, name, start_bar, bars, notes):
        return action("write_midi_notes", track=track, clip_name=name, clip_start=f"{start_bar}.1.1",
                      clip_length=f"{bars} bars", mode="replace", notes=notes)

    def note(at, length, pitches, vel):
        return {"start": f"{at}t", "duration": f"{length}t", "pitches": pitches, "velocity": vel}

    bass, keys, bells = [], [], []
    for b in range(8):
        root = roots[(b + (b // 4)) % 4]
        bass.append(note(b*ticks, ticks*(3 if b % 2 else 5)//8, [root], 90-b%3*4))
        if b in (2, 3, 5):
            bass.append(note(b*ticks+ticks*3//4, ticks//6, [root+7], 72))
        third = 3 if b in (0, 2, 3, 6) else 4
        keys.append(note(b*ticks+ticks//8, ticks*(4 if b % 3 else 5)//8,
                         [root+12, root+12+third, root+19], 65+b%3*3))
        if 2 <= b < 7:
            for j, offset in enumerate((1, 6, 12) if b % 2 else (3, 10)):
                pitch = root + 12 + contour[(b*2+j) % len(contour)]
                bells.append(note((b-2)*ticks+ticks*offset//16, ticks*(2+j)//16, [pitch], 75+3*j))
    actions.extend([clip(first, "Footfall", 1, 8, bass), clip("Window keys", "Rooms", 1, 8, keys),
                    clip("Answer bell", "Footnotes", 3, 5, bells)])
    for bar, section in ((1, "Elsewhere"), (3, "Crossing"), (7, "Return")):
        actions.append(action("edit_arrangement", operation="add", name=section, position=f"{bar}.1.1"))
    proposal = call("batch", {"dry_run": True, "label": title, "actions": actions})
    check("preview_id" in proposal, f"preview not created: {proposal}")
    check(call("apply_preview", {"preview_id": proposal["preview_id"]}).get("ok"), "apply failed")
    return sum(len(n["pitches"]) for part in (bass, keys, bells) for n in part)


def render(call, path):
    call("beat_report", {"start": "1.1.1", "bars": 8})
    result = call("bounce_and_analyze", {"range": "song", "output_path": path.name,
                  "format": "pcm16", "sample_rate": 48000, "tail_secs": .25,
                  "analyze_tracks": False, "musical_review": False})
    check(not result.get("omissions"), f"incomplete export: {result.get('omissions')}")
    with wave.open(str(path), "rb") as wav:
        check((wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) == (2, 2, 48000),
              "expected stereo 48 kHz PCM16")
        frames = wav.getnframes()
        pcm = wav.readframes(frames)
    values = array.array("h", pcm)
    if sys.byteorder != "little":
        values.byteswap()
    check(len(values) == 2*frames and frames > 48000, "short or incomplete audio")
    peak = max(abs(x) for x in values) / 32768
    rms = math.sqrt(sum(x*x for x in values) / len(values)) / 32768
    check(rms > .001 and peak < .9999, f"unexpected RMS or clipped audio: {rms}, {peak}")
    return {"frames": frames, "peak": round(peak, 7), "rms": round(rms, 7),
            "pcm_sha256": hashlib.sha256(pcm).hexdigest()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    exe, out = args.executable.resolve(strict=True), args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)  # Never touch existing sessions or evidence.
    summary = []
    for spec in SCORES:
        folder = out / spec[0]
        folder.mkdir()
        project = folder / "song.overdaw.json"
        with session(exe, project) as call:
            count = build_song(call, spec)
            before = render(call, folder / "first.wav")
        saved = json.loads(project.read_text(encoding="utf-8"))
        check(len(saved["tracks"]) == 3 and len(saved["markers"]) == 3,
              f"{spec[0]}: tracks or arrangement markers lost on save")
        saved_notes = sum(len(clip["notes"]) for t in saved["tracks"] for clip in t["clips"])
        check(saved_notes == count, f"{spec[0]}: {saved_notes}/{count} notes saved")
        num, den = map(int, spec[2].split("/"))
        expected_frames = round((8 * num * 4 / den * 60 / spec[1] + .25) * 48000)
        check(abs(before["frames"] - expected_frames) <= 1,
              f"{spec[0]}: render does not contain eight complete bars plus the requested tail")
        with session(exe, project) as call:
            after = render(call, folder / "fresh.wav")
        check(before == after, f"{spec[0]}: fresh render differs: {before} vs {after}")
        row = {"song": spec[0], "bpm": spec[1], "meter": spec[2], "notes": count, **after}
        summary.append(row)
        print(json.dumps(row), flush=True)
    (out / "results.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
