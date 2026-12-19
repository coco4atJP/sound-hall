import json
import math
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import wave

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
import patch_search as search

BINARY = TOOLS.parent / "target/release/sound-hall"
SCORE = """session 1
tempo 0 120
track lead 0 0:5 reverb=0 chorus=0
patch attack=0.002 op2.level=0.55 # attack=1
note 0 0.9 F#4 100
track other 1 0:5
patch attack=0.002
note 0 0.4 C4 90
"""


class PatchSearchTests(unittest.TestCase):
    def test_edits_only_in_selected_track(self):
        changed = search.Track(SCORE, "lead").score({"attack": 0.3, "op2.level": 1, "release": 0.5})
        self.assertIn("patch attack=0.3 op2.level=1 # attack=1\npatch release=0.5", changed)
        self.assertTrue(changed.endswith(SCORE[SCORE.index("note"):]))
        with self.assertRaises(ValueError):
            search.Track(SCORE, "missing")

    def test_distance_ignores_gain_and_does_not_cancel_opposite_channels(self):
        signal = [math.sin(math.tau * 440 * i / 8000) for i in range(800)]
        ref = search.features(signal, 8000)
        stereo = search.features([complex(x, -x) * 0.01 for x in signal], 8000)
        other = search.features([x*x for x in signal], 8000)
        self.assertLess(search.distance(ref, stereo), 1e-12)
        self.assertGreater(search.distance(ref, other), 0.2)

    def test_mono_pcm16_and_truncation(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mono.wav"
            with wave.open(str(path), "wb") as wav:
                wav.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
                wav.writeframes(struct.pack("<h", -100) * 200)
            rate, samples = search.read_wav(path)
            self.assertEqual((rate, samples), (8000, [-100+0j] * 200))
            path.write_bytes(path.read_bytes()[:-1])
            with self.assertRaises(ValueError):
                search.read_wav(path)

    def test_budget_and_seed(self):
        specs = {"x": dict(discrete=False, min=0, max=30), "y": dict(discrete=True, min=0, max=3)}
        results = []
        for _ in range(2):
            visits = []

            def loss(point):
                visits.append(point.copy())
                return abs(point["x"] - 0.2) + abs(point["y"] - 3)

            result = search.optimize(specs, {"x": 0.01, "y": 1}, loss, 24, 0)
            self.assertEqual(result["renders"], len(visits))
            self.assertLessEqual(len(visits), 24)
            self.assertLess(result["best_distance"], 0.04)
            results.append(visits)
        self.assertEqual(*results)

    @unittest.skipUnless(BINARY.exists(), "run cargo build --release first")
    def test_rendered_fm_attack_recovery(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "input.shp"
            audio = Path(tmp) / "reference.wav"
            out = Path(tmp) / "best.shp"
            source.write_text(SCORE, encoding="utf-8")
            target = SCORE.replace("attack=0.002", "attack=0.18", 1)
            subprocess.run([BINARY, "agent", "render", "-", "-o", audio, "--solo", "lead",
                            "--sample-rate", "16000", "--tail", "0.25", "--float"],
                           input=target.encode(), check=True, stdout=subprocess.DEVNULL)
            raw = subprocess.check_output([sys.executable, TOOLS / "patch_search.py",
                                           source, audio, "--track", "lead", "--tail", "0.25",
                                           "--keys", "attack", "--budget", "16", "-o", out])
            report = json.loads(raw)
            self.assertLess(report["best_distance"], 0.1 * report["baseline_distance"])
            saved = search.Track(out.read_text(encoding="utf-8"), "lead")
            self.assertAlmostEqual(saved.edits["attack"][-1], 0.18, delta=0.03)
            self.assertEqual(source.read_text(encoding="utf-8"), SCORE)


if __name__ == "__main__":
    unittest.main()
