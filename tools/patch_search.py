#!/usr/bin/env python3
"""Fit selected SoundHall patch parameters to a time-aligned WAV reference."""

import argparse
import cmath
import functools
import json
import math
import random
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path


def read_wav(path):
    """Pack L and R as a complex pair. Never cancel out-of-phase channels."""
    if path.stat().st_size > 48 * 1024**2:
        raise ValueError("expected a short reference WAV (max 48 MiB)")
    data = path.read_bytes()
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError("expected a RIFF/WAVE file")
    end = 8 + struct.unpack_from("<I", data, 4)[0]
    if end > len(data):
        raise ValueError("truncated WAV")
    offset = 12
    fmt = audio = None
    while offset + 8 <= end:
        chunk, size = struct.unpack_from("<4sI", data, offset)
        offset += 8
        if offset + size > end:
            raise ValueError("truncated WAV chunk")
        if chunk == b"fmt " and size >= 16:
            fmt = struct.unpack_from("<HHIIHH", data, offset)
        if chunk == b"data":
            audio = memoryview(data)[offset:offset + size]
        offset += size + size % 2
    if not fmt or not audio:
        raise ValueError("missing format or empty audio")
    tag, channels, rate, _, block, bits = fmt
    code = {(1, 16): "h", (3, 32): "f"}.get((tag, bits))
    if not code or channels not in (1, 2) or block != channels * bits // 8 or len(audio) % block:
        raise ValueError("expected mono or stereo PCM16 or IEEE float32 WAV")
    if not 8000 <= rate <= 192000 or not 0.02 <= len(audio) / (block * rate) <= 30:
        raise ValueError("expected 20 ms to 30 s at 8–192 kHz")
    frames = [complex(*lr) for lr in struct.iter_unpack("<" + code * channels, audio)]
    if not all(map(cmath.isfinite, frames)):
        raise ValueError("non-finite WAV sample")
    return rate, frames


@functools.lru_cache(maxsize=8)
def fft_plan(n):
    rev = [int(f"{i:0{n.bit_length() - 1}b}"[::-1], 2) for i in range(n)]
    window = [0.5 - 0.5 * math.cos(math.tau * i / n) for i in range(n)]
    roots = [cmath.exp(-1j * math.tau * k / n) for k in range(n // 2)]
    stages = [roots[::n >> (s + 1)] for s in range(n.bit_length() - 1)]
    return [(i, window[i]) for i in rev], stages


def features(frames, rate):
    """5 ms energy envelope and half-overlapped Hann spectra, normalized separately."""
    hop = round(rate * 0.005)
    envelope = [sum(abs(z)**2 for z in frames[i:i+hop]) for i in range(0, len(frames), hop)]
    n = 1 << round(math.log2(rate * 0.045))
    window, stages = fft_plan(n)
    padded = [0j] * (n // 2) + frames + [0j] * n
    spectrum = []
    for start in range(0, len(frames) + n // 2, n // 2):
        x = [padded[start + i] * w for i, w in window]
        for roots in stages:
            half = len(roots)
            for base in range(0, n, 2 * half):
                for j, w in enumerate(roots, base):
                    v = x[j + half] * w
                    x[j], x[j + half] = x[j] + v, x[j] - v
        # Positive + negative bins of FFT(L+iR) give combined stereo power.
        spectrum.extend(abs(x[k])**2 + abs(x[-k])**2 for k in range(n // 2 + 1))

    def unit(power):
        # Compress dynamic range to retain quieter partials and note releases.
        vec = [v**0.25 for v in power]
        norm = math.sqrt(sum(v*v for v in vec))
        return [v / norm for v in vec] if norm else []

    return unit(envelope), unit(spectrum)


def distance(reference, candidate):
    if not candidate[0]:
        return 1.0
    return sum(math.dist(a, b)**2 for a, b in zip(reference, candidate)) / 4.0


class Track:
    """Keep the agent's source intact except for requested patch values."""
    def __init__(self, text, track_id):
        self.lines = text.splitlines(keepends=True)
        self.header = None
        self.edits = {}
        active = False
        for i, line in enumerate(self.lines):
            tokens = list(re.finditer(r"\S+", re.split(r"(?<!\S)#", line, 1)[0]))
            if not tokens:
                continue
            command = tokens[0][0]
            if command == "track":
                if len(tokens) < 4:
                    raise ValueError(f"invalid track at line {i+1}")
                active = tokens[1][0] == track_id
                if active:
                    self.header = i
                    self.preset = tokens[3][0]
            if active and command == "patch":
                for token in tokens[1:]:
                    key, value = token[0].split("=", 1)
                    self.edits[key] = (i, token.start() + len(key) + 1, token.end(), float(value))
        if self.header is None or self.preset == "drums":
            raise ValueError(f"expected a melodic track named {track_id!r}")

    def score(self, values):
        lines = self.lines[:]
        replacements, additions = [], []
        for key, value in values.items():
            if key in self.edits:
                i, start, end, _ = self.edits[key]
                replacements.append((i, start, end, str(value)))
            else:
                additions.append(f"{key}={value}")
        for i, start, end, v in sorted(replacements, reverse=True):
            lines[i] = lines[i][:start] + v + lines[i][end:]
        if additions:
            # A waveform change can enable a control on a later line.
            after = max((e[0] for e in self.edits.values()), default=self.header)
            lines[after] = lines[after].rstrip("\r\n") + "\n"
            lines.insert(after + 1, "patch " + " ".join(additions) + "\n")
        return "".join(lines)


def optimize(specs, initial, evaluate, budget, seed):
    """Coordinate search with shrinking steps and random joint proposals."""
    rng = random.Random(seed)
    keys = list(initial)
    if all(specs[k]["discrete"] for k in keys):
        size = math.prod(int(specs[k]["max"] - specs[k]["min"]) + 1 for k in keys)
        budget = min(budget, size)
    baseline = best = evaluate(initial)
    winner = initial
    seen = {tuple(sorted(initial.items()))}

    def attempt(candidate):
        nonlocal winner, best
        entry = tuple(sorted(candidate.items()))
        if entry in seen or len(seen) >= budget or best == 0:
            return
        seen.add(entry)
        loss = evaluate(candidate)
        if loss < best:
            best, winner = loss, candidate

    for iteration in range(budget):
        if len(seen) >= budget or best == 0:
            break
        rng.shuffle(keys)
        joint = {}
        for key in keys:
            spec = specs[key]
            lo, hi = spec["min"], spec["max"]
            if spec["discrete"]:
                choices = list(range(int(lo), int(hi) + 1))
                rng.shuffle(choices)
                joint[key] = choices[0]
                for choice in choices:
                    attempt({**winner, key: choice})
                continue
            # Map broad positive ranges (e.g. envelope times or Hz) in log space.
            bias = 1000 if lo >= 0 and hi - lo > 4 else 0

            def decode(t):
                t = max(0, min(1, t))
                if bias:
                    t = math.expm1(t * math.log1p(bias)) / bias
                return max(lo, min(hi, lo + t * (hi - lo)))

            t = (winner[key] - lo) / (hi - lo)
            if bias:
                t = math.log1p(t * bias) / math.log1p(bias)
            step = 0.375 * 0.5**(iteration % 14)
            joint[key] = decode(rng.random())
            for x in (t - step, t + step):
                attempt({**winner, key: decode(x)})
        attempt(joint)

    return {"baseline_distance": baseline, "best_distance": best,
            "renders": len(seen), "parameters": winner}


def fit(args):
    if args.budget < 1 or not 0.1 <= args.tail <= 60 or len(args.keys) != len(set(args.keys)):
        raise ValueError("use budget >= 1, tail in [0.1,60] and distinct keys")
    if args.output.exists():
        raise ValueError("choose a new output file to preserve the inputs")
    if args.source.stat().st_size > 4 * 1024**2:
        raise ValueError("session exceeds 4 MiB")
    text = args.source.read_text(encoding="utf-8")
    track = Track(text, args.track)
    cli = [args.binary, "agent"]
    # Follow the session compiler's per-line key order for conditional controls.
    keys = sorted(track.edits, key=lambda k: (track.edits[k][0], k))
    edits = [f"{key}={track.edits[key][-1]}" for key in keys]
    raw = subprocess.run([*cli, "patch", track.preset, *edits], capture_output=True, check=True)
    specs = json.loads(raw.stdout)["parameters"]
    initial = {}
    for key in args.keys:
        if key not in specs:
            raise ValueError(f"{key} not available for {track.preset}")
        initial[key] = track.edits[key][-1] if key in track.edits else specs[key]["value"]

    rate, audio = read_wav(args.target)
    target = features(audio, rate)
    if not target[0]:
        raise ValueError("silent target")

    def score(values):
        changes = {k: v for k, v in values.items() if v != initial[k]}
        return track.score(changes) if changes else text

    with tempfile.TemporaryDirectory() as tmp:
        wav = Path(tmp) / "candidate.wav"
        command = [*cli, "render", "-", "-o", wav, "--float", "--sample-rate", str(rate),
                   "--solo", args.track, "--tail", str(args.tail), "--until", str(len(audio)/rate)]

        rejected = []

        def evaluate(values):
            proc = subprocess.run(command, input=score(values).encode(), capture_output=True)
            if proc.returncode == 2 and values != initial:
                # An otherwise valid wave/formant edit may disable another control.
                diagnostic = json.loads(proc.stderr)
                if diagnostic.get("line") is not None:
                    rejected.append(diagnostic)
                    return 1.0
            proc.check_returncode()
            sr, candidate = read_wav(wav)
            if sr != rate:
                raise ValueError("renderer did not honor reference sample rate")
            candidate = candidate[:len(audio)]
            candidate.extend([0j] * (len(audio) - len(candidate)))
            return distance(target, features(candidate, rate))

        result = optimize(specs, initial, evaluate, args.budget, args.seed)

    if rejected:
        result["renders"] -= len(rejected)
        result.update(rejected=len(rejected), first_rejection=rejected[0])
    with args.output.open("x", encoding="utf-8") as f:
        f.write(score(result["parameters"]))
    return dict(result, track=args.track, seed=args.seed, budget=args.budget, sample_rate=rate,
                seconds=len(audio) / rate, tail=args.tail, output=str(args.output))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("target", type=Path)
    parser.add_argument("--track", required=True)
    parser.add_argument("--keys", nargs="+", required=True)
    parser.add_argument("--budget", type=int, default=32)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--tail", type=float, default=1.5)
    parser.add_argument("--binary", default=str(Path(__file__).resolve().parents[1] /
                                               "target/release/sound-hall"))
    parser.add_argument("-o", "--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(fit(args), allow_nan=False))
    except subprocess.CalledProcessError as exc:
        parser.error(exc.stderr.decode(errors="replace") or str(exc))
    except (ValueError, OSError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
