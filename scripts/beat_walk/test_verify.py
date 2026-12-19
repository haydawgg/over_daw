"""Negative controls for the signal checker; no sound device, ffmpeg or fixtures."""
import importlib.util
import io
import math
from contextlib import redirect_stdout
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("gate", Path(__file__).with_name("verify.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class SignalTest(unittest.TestCase):
    notes = [(.10, .50, 60), (.70, 1.10, 74)]

    def make(self, mute_final=False, truncate_final=False, wrong_final=False):
        # Loud broad-spectrum impulses throughout; a whole-file RMS gate passes
        # all three broken cases, even when the last note has gone missing.
        s = [.4 if i % 121 == 0 else 0.0 for i in range(int(1.2*gate.RATE))]
        for a, b, p in self.notes:
            if p == 74 and mute_final:
                continue
            if p == 74 and truncate_final:
                b = a + (b-a)*.53
            f = 440*2**(((60 if p == 74 and wrong_final else p)-69)/12)
            for i in range(int(a*gate.RATE), int(b*gate.RATE)):
                s[i] += .15*math.sin(2*math.pi*f*i/gate.RATE)
        return s

    def test_truncated_midi_and_equally_truncated_audio_do_not_validate_each_other(self):
        # A round trip that damages the late note in *both* MIDI and waveform
        # agrees with itself. The independently specified input duration wins.
        with redirect_stdout(io.StringIO()):
            trimmed = [self.notes[0], (.70, .90, 74)]
            gate.phrase_signal(self.make(truncate_final=True), trimmed, "self-consistent damage")
            gate.check_hold_ticks([608, 594])
            with self.assertRaises(gate.GateError):
                gate.check_hold_ticks([608, 300])

    def test_good_phrase_and_three_false_green_controls(self):
        with redirect_stdout(io.StringIO()):
            gate.phrase_signal(self.make(), self.notes, "good")
            for case in ("mute_final", "truncate_final", "wrong_final"):
                with self.subTest(case=case):
                    s = self.make(**{case: True})
                    self.assertGreater(gate.rms(s), .005)
                    with self.assertRaises(gate.GateError):
                        gate.phrase_signal(s, self.notes, case)


if __name__ == "__main__":
    unittest.main()
