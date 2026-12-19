"""Fail closed on the saved *and heard* song. Uses only Python stdlib and ffmpeg."""
import array
import json
import math
from pathlib import Path
import subprocess
import sys

BAR, PPQ, RATE = 3840, 960, 12000
PITCHES = (60, 74)  # A and L on OverDAW's default C4 computer-keyboard octave


class GateError(Exception):
    pass


def check(ok, message):
    if not ok:
        raise GateError(message)
    print("ok  ", message)


def one(items, description):
    items = list(items)
    check(len(items) == 1, f"{description} (found {len(items)})")
    return items[0]


def track(song, name):
    return one((t for t in song["tracks"] if t["name"] == name), f"unique {name} track")


def hit(clip, lane, step):
    return clip["pattern"]["variations"][0].get(str(lane * 64 + step))


def check_hold_ticks(durations):
    # Both key-downs in frames.py span at least 600 engine ticks independently
    # of the contents of the saved file. Allow one 16th-note grid's half-step
    # (120 ticks) for quantization and device-clock publication jitter.
    check(all(n >= 600-120 for n in durations),
          f"recorded holds match the independent 600-tick gesture (minimum 480; got {durations})")


def inspect_song(before, project):
    baseline = one((c for c in track(before, "Drums 2")["clips"] if c.get("pattern")),
                   "one original before the copy was placed")
    patterns = sorted((c for c in track(project, "Drums 2")["clips"] if c.get("pattern")),
                      key=lambda c: c["start_tick"])
    check([c["start_tick"] for c in patterns] == [0, 4 * BAR], "exactly two patterns at bars 1 and 5")
    original, copy = patterns
    check(original == baseline, "entire bar-1 clip unchanged from its native checkpoint")
    check(original["id"] != copy["id"], "independent clip IDs")
    check(hit(original, 0, 1) is not None and hit(original, 0, 2) is None,
          "added kick survived; undone kick did not")
    check((hit(original, 2, 6) or {}).get("nudge") == 80, "hat retains both timing nudges")
    check(hit(copy, 0, 1) is not None and hit(copy, 1, 2) is not None and hit(original, 1, 2) is None,
          "copy retained kick and independently restored its snare after Undo/Redo")
    lead = track(project, "Lead Synth")
    check([t["id"] for t in project["tracks"] if t.get("armed")] == [lead["id"]],
          "the lead, not the last edited drum channel, is the sole armed destination")
    notes = []
    for t in project["tracks"]:
        for c in t["clips"]:
            for n in c.get("notes", []):
                tick = c["start_tick"] + n["start_tick"] - c.get("offset_ticks", 0)
                if tick >= 5 * BAR:
                    notes.append((tick, n["duration_ticks"], n["pitch"], t["id"], c))
    notes.sort(key=lambda n: n[0])
    check([n[2] for n in notes] == list(PITCHES), "exactly C4 then D5 in the new bar-6 phrase")
    check_hold_ticks([n[1] for n in notes])
    check(all(tid == lead["id"] and not c.get("muted") and
              at + length <= c["start_tick"] + c["length_ticks"]
              for at, length, _, tid, c in notes), "both sustained, untrimmed notes are on the lead")
    check(notes[1][0] > notes[0][0] + notes[0][1] + 240, "a rest separates the final D5")
    check(not project.get("tempo_points"), "fixture uses the expected constant tempo")
    sec = 60 / (project["transport"]["bpm"] * PPQ)
    return [(at * sec, (at + length) * sec, pitch) for at, length, pitch, _, _ in notes], sec


def decode(path):
    raw = subprocess.check_output(["ffmpeg", "-nostdin", "-v", "error", "-i", str(path),
                                   "-af", "pan=mono|c0=c0", "-ar", str(RATE), "-f", "f32le", "-"])
    return floats("f", raw)


def floats(kind, data):
    a = array.array(kind)
    a.frombytes(data)
    if sys.byteorder != "little":
        a.byteswap()
    return a


def rms(samples):
    return math.sqrt(sum(x*x for x in samples) / max(1, len(samples)))


def tone(samples, pitch):
    """Amplitude at the played fundamental (Goertzel), not a generic peak or mix RMS."""
    if not samples:
        return 0
    coeff = 2 * math.cos(2 * math.pi * 440 * 2**((pitch - 69)/12) / RATE)
    a = b = 0.
    for x in samples:
        a, b = x + coeff*a - b, a
    return 2 * math.sqrt(max(0, a*a + b*b - coeff*a*b)) / len(samples)


def phrase_signal(audio, notes, label):
    for start, end, pitch in notes:
        # Test two separate parts of each held note. Merely sounding at note-on
        # is insufficient when the end of the final note has been chopped off.
        for lo, hi in ((.15, .45), (.65, .92)):
            a, b = start+(end-start)*lo, start+(end-start)*hi
            check(b*RATE <= len(audio), f"{label} covers note {pitch} through {b:.2f}s")
            window = audio[int(a*RATE):int(b*RATE)]
            strength = tone(window, pitch)
            other = tone(window, next(p for p in PITCHES if p != pitch))
            check(strength > max(.001, 3*other, .18*rms(window)),
                  f"{label} pitched {pitch} at {a:.2f}–{b:.2f}s (amplitude {strength:.4f})")


def heard_live(raw):
    audio = [n / 32768 for n in floats("h", raw)]
    # The independent device monitor starts before the second process. Align
    # by two ordered sustained tones rather than assuming process startup time.
    detected = []
    hop = RATE // 20
    for ix in range(0, len(audio)-hop+1, hop):
        window = audio[ix:ix+hop]
        levels = [tone(window, pitch) for pitch in PITCHES]
        p = max(range(2), key=levels.__getitem__)
        quality = max(.001, .18*rms(window), 3*levels[1-p])
        detected.append(PITCHES[p] if levels[p] > quality else None)
    runs = []
    import itertools
    for pitch, group in itertools.groupby(detected):
        length = sum(1 for _ in group)
        if pitch is not None and length >= 2:
            runs.append(pitch)
    check(any(pair == PITCHES for pair in zip(runs, runs[1:])),
          f"fresh-process playback produced both pitches in order on the private output ({runs})")


def verify(out):
    notes, sec = inspect_song(json.loads((out/"bar-1.overdaw.json").read_text()),
                              json.loads((out/"walk.overdaw.json").read_text()))
    mix = decode(out/"walk.wav")
    lead = decode(one((out/"stems").glob("* - Lead Synth.wav"), "native isolated lead stem"))
    drums = decode(one((out/"stems").glob("* - Drums 2.wav"), "native edited drum stem"))
    for start in (0, 4*BAR):
        level = rms(drums[int(start*sec*RATE):int((start+BAR)*sec*RATE)])
        check(level > .002, f"edited drum channel audible at bar {1+start//BAR} ({level:.4f} RMS)")
    phrase_signal(lead, notes, "isolated lead")
    # At bar 6 the four-bar copy is still playing. A kick can bury the
    # fundamental in the master even when the lead stem is healthy. Measure
    # drum-to-master gain immediately *before* the new phrase, then null that
    # exact, time-aligned stem. A master containing only drums has no residual
    # pitched lead and fails. The rendered master itself stays untouched.
    start, stop = (int(t*sec*RATE) for t in (5*BAR-720, 5*BAR-120))
    x, y = mix[start:stop], drums[start:stop]
    power = sum(n*n for n in y)
    check(len(x) == len(y) == stop-start and power > .01, "drum-only master reference present")
    gain = sum(a*b for a, b in zip(x, y)) / power
    residual = [a-gain*b for a, b in zip(x, y)]
    check(.05 < gain < 2 and rms(residual) < .15*rms(x),
          f"isolated drum stem matches the master before the lead (gain {gain:.3f})")
    master_lead = [a-gain*b for a, b in zip(mix, drums)]
    phrase_signal(master_lead, notes, "master after subtracting matched drum backing")
    heard_live((out/"playback.s16le").read_bytes())


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]))
    except (GateError, OSError, ValueError, subprocess.CalledProcessError) as err:
        sys.exit(f"FAIL {err}")
