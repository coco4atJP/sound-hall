"""End-to-end contracts for a host that knows nothing about the Rust API."""
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
ENGINE = ROOT / "target/release/sound-hall"
SESSION = """session 1
tempo 0 100
tempo 2 144 ramp
end 3
track glass 0 0:5 chorus=30
patch op2.ratio=2.2 attack=0.012
curve timbre 0=42 1=80 2=34
note 0 1.3 C4,E4,B4 94
track left 3 0:81 pan=0 volume=82
note 0.25 0.5 A3 80
"""


def agent(*args, score=SESSION, success=True):
    result = subprocess.run([ENGINE, "agent", *args], input=score.encode(),
                            capture_output=True)
    if success:
        assert not result.returncode, result.stderr
        return json.loads(result.stdout)
    assert result.returncode == 2 and not result.stdout, result
    return json.loads(result.stderr)


@unittest.skipUnless(ENGINE.is_file(), "cargo build --release first")
class AgentTests(unittest.TestCase):
    def test_discovery_and_validation(self):
        info = agent("list")
        self.assertEqual((len(info["presets"]), len(info["drums"])), (203, 47))
        self.assertEqual(len({(p["bank"], p["program"]) for p in info["presets"]}), 203)
        params = agent("patch", "0:81", "osc1_wave=4")["parameters"]
        self.assertEqual(params["osc1_wave"]["choices"][4], "pulse")
        self.assertIn("osc1_width", params)
        bad = agent("check", "-", score=SESSION.replace("op2.ratio", 'op"2.ratio'), success=False)
        self.assertEqual(bad["line"], 6)
        self.assertIn('op"2.ratio', bad["error"])
        agent("render", "-", "--solo", "missing", success=False)
        agent("check", "-", score="tempo 120\nc1e-320", success=False)
        for path in sorted((ROOT / "examples").glob("*.shp")):
            self.assertGreater(agent("check", path)["track_count"], 0)

    def test_compiled_events_and_patch(self):
        s = agent("check", "-", "--events", "--solo", "glass")
        self.assertEqual(s["track_count"], 1)
        glass = s["session_tracks"][0]
        self.assertTrue(glass["custom"])
        self.assertEqual(glass["instrument"]["parameters"]["op2.ratio"]["value"], 2.2)
        self.assertTrue(all(e[2] == 0 for e in s["events"]))
        self.assertEqual(len([e for e in s["events"] if e[1] == "on"]), 3)
        self.assertEqual(s["duration_secs"], agent("check", "-")["duration_secs"])

    def test_excerpt_has_exact_pre_roll_and_preserves_the_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            full, part = (Path(tmp) / n for n in ("all.wav", "part.wav"))
            base = ["render", "-", "--float", "--sample-rate", "16000"]
            agent(*base, "-o", full)
            r = agent(*base, "-o", part, "--from", "0.5", "--until", "0.9")
            self.assertEqual(r["audio"]["frames"], 6400)
            self.assertEqual(r["start_frame"], 8000)
            self.assertEqual(struct.unpack_from("<H", part.read_bytes(), 20)[0], 3)
            self.assertEqual(part.read_bytes()[44:], full.read_bytes()[44+8000*8:44+14400*8])
            bad = Path(tmp) / "song.shp"
            bad.write_text(SESSION, encoding="utf-8")
            agent("render", bad, "-o", bad, success=False)
            self.assertEqual(bad.read_text(encoding="utf-8"), SESSION)

    def test_hall_controls_and_step_location(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "stage.wav"
            args = ["render", "-", "--sample-rate", "16000", "--from", "0.25",
                    "--until", "1", "--room-size", "0.92", "--damp", "0.3"]
            data = agent(*args, "-o", output)
            self.assertEqual(data["hall"], dict(size=0.92, damp=0.3, mix=0.48, tail_seconds=4))
            samples = list(struct.iter_unpack("<hh", output.read_bytes()[44:]))
            steps = [max(abs(l1-l0), abs(r1-r0)) for (l0,r0),(l1,r1)
                     in zip(samples,samples[1:])]
            self.assertAlmostEqual(data["max_step"], max(steps)/32767, delta=1e-6)
            self.assertEqual(steps[data["max_step_frame"]-4001], max(steps))
            for flag, value in [("--room-size", "1"), ("--damp", "-1"), ("--damp", "nan")]:
                self.assertIn(flag, agent("render", "-", flag, value, success=False)["error"])

    def test_measured_gain_matching_and_peak_constraint(self):
        base = ["render", "-", "--sample-rate", "16000"]
        r = agent(*base, "--target-lufs", "-30")
        self.assertAlmostEqual(r["audio"]["integrated_lufs"], -30, delta=0.1)
        self.assertFalse(r["peak_capped"])
        capped = agent(*base, "--target-lufs", "-2", "--peak-db", "-8")
        self.assertTrue(capped["peak_capped"])
        self.assertLessEqual(capped["audio"]["true_peak_dbtp"], -7.99)
        self.assertEqual(capped["audio"]["invalid_samples"], 0)
        self.assertEqual(capped["audio"]["clipped_samples"], 0)
        silent = "session 1\ntrack mute 0 0:5 volume=0\nnote 0 1 C4 120"
        self.assertIsNone(agent(*base, score=silent)["audio"]["integrated_lufs"])
        agent(*base, "--target-lufs", "-20", score=silent, success=False)


if __name__ == "__main__":
    unittest.main()
