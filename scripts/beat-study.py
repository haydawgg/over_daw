#!/usr/bin/env python3
"""Tools for the beat-to-export study (docs/qa/beat-to-export-study.md).

  beat-study.py check PROJECT.overdaw.json MIX.wav
      Check one session's saved files: the beat at bar 1, its copy at bar 5,
      whether the copy was changed, and whether the WAV passes the Export
      measure. Exit 0 when every check passes, 1 otherwise.

  beat-study.py tally SHEET.csv
      Score a filled data sheet (docs/qa/beat-to-export-study-sheet.csv)
      against the study's decision rule. Exit 0 when Pattern Desk can become
      the default, 1 when a rule fails, 2 while the sheet is incomplete.

Standard library only.
"""
import array
import csv
import json
import math
import statistics
import struct
import sys

PPQ = 960


# ---------------------------------------------------------------- check


def bar_ticks(project):
    sig = project["transport"]["time_signature"]
    return PPQ * 4 * sig["numerator"] // sig["denominator"]


def first_bar(clip, bar):
    """What one bar of the clip plays: (pitch, tick within the bar, velocity)."""
    notes = set()
    for n in clip.get("notes", []):
        start = n["start_tick"] - clip.get("offset_ticks", 0)
        if 0 <= start < bar:
            notes.add((n["pitch"], start, n.get("velocity")))
    return notes


def pattern_cells(clip):
    """The step pattern's hits, or None for a piano-roll clip."""
    pattern = clip.get("pattern")
    return None if pattern is None else json.dumps(pattern["variations"], sort_keys=True)


def read_wav(path):
    data = open(path, "rb").read()
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError("not a RIFF/WAVE file")
    i, fmt, samples = 12, None, None
    while i + 8 <= len(data):
        cid, size = data[i:i + 4], struct.unpack("<I", data[i + 4:i + 8])[0]
        if cid == b"fmt ":
            chunk = data[i + 8:i + 8 + size]
            fmt = struct.unpack("<HHIIHH", chunk[:16])
        elif cid == b"data":
            samples = data[i + 8:i + 8 + size]
        i += 8 + size + (size & 1)
    tag, channels, rate, _, _, bits = fmt
    if tag == 0xFFFE and len(chunk) >= 26:  # WAVE_FORMAT_EXTENSIBLE: tag opens the subformat GUID
        tag = struct.unpack("<H", chunk[24:26])[0]
    if (tag, bits) == (1, 16):
        pcm, scale = array.array("h", samples), 32768.0
    elif (tag, bits) == (1, 24):
        pcm = array.array("i", (int.from_bytes(samples[k:k + 3], "little", signed=True)
                                for k in range(0, len(samples) - 2, 3)))
        scale = 8388608.0
    elif (tag, bits) == (3, 32):
        pcm, scale = array.array("f", samples), 1.0
    else:
        raise ValueError(f"unsupported WAV format tag {tag}, {bits} bit")
    return pcm, scale, channels, rate


def rms(pcm, scale, channels, rate, t0, t1):
    a, b = int(t0 * rate) * channels, int(t1 * rate) * channels
    part = pcm[a:b]
    return math.sqrt(sum((x / scale) ** 2 for x in part) / max(1, len(part)))


def check(project_path, wav_path):
    project = json.load(open(project_path))
    bar = bar_ticks(project)
    bar5 = 4 * bar
    bpm = project["transport"]["bpm"]
    results = []

    def report(ok, what):
        results.append(ok)
        print(("ok   " if ok else "FAIL ") + what)

    def note(what):
        print("     " + what)

    # The beat is the track with a clip starting at bar 5 and one covering bar 1.
    candidates = []
    for track in project["tracks"]:
        clips = track.get("clips", [])
        copies = [c for c in clips if c["start_tick"] == bar5]
        originals = [c for c in clips if c["start_tick"] <= 0 < c["start_tick"] + c["length_ticks"]]
        if copies and originals:
            candidates.append((track, originals[0], copies[0]))
    report(bool(candidates), "a track has the beat at bar 1 and a copy starting at bar 5")
    if not candidates:
        starts = sorted({(t["name"], c["start_tick"] // bar + 1)
                         for t in project["tracks"] for c in t.get("clips", [])})
        note("clips start at (track, bar): " + ", ".join(f"{n} {b}" for n, b in starts))
    else:
        if len(candidates) > 1:
            note("several tracks qualify: " + ", ".join(t["name"] for t, _, _ in candidates)
                 + "; checking the first")
        track, original, copy = candidates[0]
        note(f"track: {track['name']}")
        report(original["start_tick"] + original["length_ticks"] <= bar5,
               "the original ends before the copy starts")
        same_pattern = pattern_cells(original) is not None and pattern_cells(original) == pattern_cells(copy)
        same_notes = first_bar(original, bar) == first_bar(copy, bar)
        report(not (same_pattern or (pattern_cells(original) is None and same_notes)),
               "the copy is different from the original (task step 4)")
        covered = all(any(c["start_tick"] < (i + 1) * bar
                          and c["start_tick"] + c["length_ticks"] > i * bar
                          for c in track["clips"]) for i in range(8))
        report(covered, "a clip on the beat track covers each of the first eight bars")
        hits = len(first_bar(original, bar))
        note(f"bar 1 plays {hits} note(s); compare it with the step-2 beat in the recording")

    try:
        pcm, scale, channels, rate = read_wav(wav_path)
    except (OSError, ValueError) as err:
        report(False, f"the export is a readable WAV ({err})")
    else:
        seconds = len(pcm) / channels / rate
        eight_bars = 8 * bar / PPQ * 60 / bpm
        report(seconds + 1 / rate >= eight_bars,
               f"the export includes eight bars ({seconds:.2f} s >= {eight_bars:.2f} s)")
        level = rms(pcm, scale, channels, rate, 0, seconds)
        report(level > 0.005, f"the export is not silent (RMS {level:.4f})")
        t5 = bar5 / PPQ * 60 / bpm
        level5 = rms(pcm, scale, channels, rate, t5, t5 + bar / PPQ * 60 / bpm)
        report(level5 > 0.005, f"bar 5 is audible in the export (RMS {level5:.4f})")
    return 0 if all(results) else 1


# ---------------------------------------------------------------- tally

YES, NO = {"yes", "y", "true", "1"}, {"no", "n", "false", "0"}


def flag(row, key):
    value = row.get(key, "").strip().lower()
    return True if value in YES else False if value in NO else None


def number(row, key):
    try:
        return float(row.get(key, "").strip())
    except ValueError:
        return None


def tally(sheet_path):
    rows = [r for r in csv.DictReader(open(sheet_path, newline=""))
            if r.get("group", "").strip()]
    verdicts = []

    def rule(status, text):
        verdicts.append(status)
        print(f"{status:<10} {text}")

    groups = {g: [r for r in rows if r["group"].strip().lower() == g] for g in ("new", "experienced")}
    print(f"{len(rows)} participant(s): {len(groups['new'])} new, {len(groups['experienced'])} experienced")
    full = len(groups["new"]) >= 6 and len(groups["experienced"]) >= 6

    # 1. Time to first sound for new users.
    desk = [number(r, "first_sound_desk_s") for r in groups["new"]]
    classic = [number(r, "first_sound_classic_s") for r in groups["new"]]
    if not full or None in desk or None in classic:
        rule("INCOMPLETE", "new users' first sound: need 6 new participants with both times")
    else:
        d, c = statistics.median(desk), statistics.median(classic)
        rule("PASS" if d < 60 and d <= c else "FAIL",
             f"new users' median first sound: Desk {d:.0f} s (< 60 s, <= Classic {c:.0f} s)")

    arranged = [number(r, "eight_bars_desk_s") for r in rows]
    if not full or None in arranged:
        rule("INCOMPLETE", "eight bars: need eight_bars_desk_s for all participants")
    else:
        seconds = statistics.median(arranged)
        rule("PASS" if seconds < 180 else "FAIL",
             f"median time to eight bars with variation: {seconds:.1f} s (< 180 s)")

    # 2. Unaided Pattern Desk completion.
    # Rules 2, 3, 4 and 6 report FAIL as soon as the filled rows already
    # break them, so a partial sheet shows a lost rule early.
    done = [flag(r, "completed_desk") for r in rows]
    assists = [number(r, "assists_desk") for r in rows]
    known = [(ok, a) for ok, a in zip(done, assists) if ok is not None and a is not None]
    helped = sum(1 for ok, a in known if not ok or a > 0)
    if helped > 2:
        rule("FAIL", f"finished Pattern Desk unaided: {helped} needed help or did not finish (at most 2 of 12)")
    elif not full or len(known) < len(rows):
        rule("INCOMPLETE", f"unaided Desk completion: need completed_desk and assists_desk for 12"
             f" ({helped} needed help so far)")
    else:
        unaided = len(rows) - helped
        rule("PASS" if unaided >= 10 else "FAIL", f"finished Pattern Desk unaided: {unaided} of {len(rows)} (>= 10)")

    # 3. Wrong-track edits.
    wrong = [number(r, "wrong_track_desk") for r in rows]
    recovered = [number(r, "wrong_track_desk_recovered") for r in rows]
    total = sum(x for x in wrong if x is not None)
    fixed = sum(x or 0 for x in recovered)
    text = f"wrong-track edits in Desk: {total:.0f} (<= 1), recovered by Undo: {fixed:.0f}"
    if total > 1 or (fixed < total and None not in recovered):
        rule("FAIL", text)
    elif not full or None in wrong or (total and None in recovered):
        rule("INCOMPLETE", "wrong-track edits: need wrong_track_desk for 12; " + text)
    else:
        rule("PASS" if fixed >= total else "FAIL", text)

    # 4. Undo in every session.
    undo = [flag(r, k) for r in rows for k in ("undo_ok_classic", "undo_ok_desk")]
    bad = [r["id"] for r in rows
           if flag(r, "undo_ok_classic") is False or flag(r, "undo_ok_desk") is False]
    if bad:
        rule("FAIL", f"Undo restored correctly in every session (not: {', '.join(bad)})")
    elif not full or None in undo:
        rule("INCOMPLETE", "Undo: need undo_ok_classic and undo_ok_desk for 12")
    else:
        rule("PASS", "Undo restored correctly in every session")

    # 5. Keyboard-only sessions.
    status, notes = "PASS", []
    for g, members in groups.items():
        keys = [r for r in members if flag(r, "keyboard_only")]
        if len(keys) < 2:
            status = "INCOMPLETE"
            notes.append(f"{g}: {len(keys)} of 2 keyboard sessions")
            continue
        for r in keys:
            finished, fixed = flag(r, "keyboard_finished"), flag(r, "keyboard_blockers_fixed")
            if finished is None or (finished is False and fixed is None):
                status = "INCOMPLETE" if status == "PASS" else status
                notes.append(f"{r['id']}: keyboard result missing")
            elif not finished and not fixed:
                status = "FAIL"
                notes.append(f"{r['id']}: blocked, fix not merged")
    rule(status, "keyboard-only participants finish, or their blockers are fixed"
         + (f" ({'; '.join(notes)})" if notes else ""))

    # 6. Layout at 1080p and 150%.
    scaled = [r for r in rows if r.get("display", "").strip().lower() in ("1080p150", "1920x1080@150")]
    layout = [flag(r, "blocking_layout_desk") for r in scaled]
    bad = [r["id"] for r, b in zip(scaled, layout) if b]
    if bad:
        rule("FAIL", f"no blocking layout problem at 1080p/150% (seen: {', '.join(bad)})")
    elif not full or not scaled or None in layout:
        rule("INCOMPLETE", "layout at 1080p/150%: need blocking_layout_desk for every 1080p150 session")
    else:
        rule("PASS", "no blocking layout problem at 1080p/150%")

    if "FAIL" in verdicts:
        print("\nVerdict: keep Classic as the default; file each failing finding.")
        return 1
    if "INCOMPLETE" in verdicts:
        print("\nVerdict: incomplete.")
        return 2
    print("\nVerdict: Pattern Desk can become the default.")
    return 0


if __name__ == "__main__":
    args = sys.argv[1:]
    if len(args) == 3 and args[0] == "check":
        sys.exit(check(args[1], args[2]))
    if len(args) == 2 and args[0] == "tally":
        sys.exit(tally(args[1]))
    sys.exit(__doc__)
