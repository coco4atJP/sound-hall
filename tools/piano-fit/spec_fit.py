"""Measure the attack spectral envelope (per partial) of reference and model notes and derive
a smoothed correction table (dB) on a note x velocity x frequency grid."""
import os
SAL = os.environ.get('SAL_DIR', 'work/sal')
import json, sys, re, glob, numpy as np, soundfile as sf
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fm import midi_of
LAYERS = {4: 40, 8: 70, 12: 95, 16: 125}
FREQS = [25 * 2 ** (k / 3) for k in range(30)]  # 25 Hz .. ~16 kHz, third octaves
def partials(path, midi, fmax=12000.0):
    x, sr = sf.read(path, always_2d=True); x = x.mean(1)
    a = np.abs(x); o = np.argmax(a > a.max() * 0.02); x = x[o:]
    seg = x[int(0.02 * sr):int(1.02 * sr)]; N = 1 << 19
    S = np.abs(np.fft.rfft(seg * np.hanning(len(seg)), N)); fr = np.fft.rfftfreq(N, 1 / sr)
    def peak(f, span):
        m = (fr > f * (1 - span)) & (fr < f * (1 + span))
        if not m.any(): return None
        j = np.flatnonzero(m)[np.argmax(S[m])]; return fr[j]
    f0n = 440 * 2 ** ((midi - 69) / 12); f1 = peak(f0n, 0.03); B = 0.0; fs = []
    for n in range(1, 400):
        g = n * f1 * np.sqrt(1 + B * n * n)
        if g > min(fmax, 0.45 * sr): break
        f = peak(g, min(0.25 / n, 0.012 / np.sqrt(n) + 0.004)); fs.append(f)
        if n >= 3 and n <= 40:
            ns = np.arange(1, n + 1); y = (np.array(fs) / (ns * f1)) ** 2
            A = np.vstack([ns ** 2 - 1, np.ones(n)]).T; B = max(0.0, np.linalg.lstsq(A, y - 1, rcond=None)[0][0])
    # attack level per partial: short-time spectrum of the first 120 ms (after 10 ms)
    W = int(0.12 * sr); s = x[int(0.01 * sr):int(0.01 * sr) + W] * np.hanning(W); N2 = 1 << 17
    P = np.abs(np.fft.rfft(s, N2)) ** 2; F = np.fft.rfftfreq(N2, 1 / sr)
    out = []
    for f in fs:
        bw = max(6.0, 0.25 * f1)
        m = (F > f - bw) & (F < f + bw)
        out.append((f, 10 * np.log10(P[m].max() + 1e-20)))
    return np.array(out)
def envelope(pp, grid):
    f = pp[:, 0]; l = pp[:, 1]
    lf = np.log2(f); g = np.log2(grid); res = []
    for x in g:
        w = np.exp(-0.5 * ((lf - x) / (1 / 3)) ** 2)
        res.append(np.sum(w * l) / np.sum(w) if w.sum() > 1e-3 else np.nan)
    res = np.array(res)
    # hold edge values outside the measured partial range
    ok = np.flatnonzero(~np.isnan(res))
    res[:ok[0]] = res[ok[0]]; res[ok[-1] + 1:] = res[ok[-1]]
    return res
if __name__ == '__main__':
    model_dir, out = sys.argv[1], sys.argv[2]
    notes = sorted({midi_of(p.split('/')[-1]) for p in glob.glob(f'{SAL}/*.flac')})
    grid = np.array(FREQS); table = np.zeros((len(notes), 4, len(grid)))
    for i, midi in enumerate(notes):
        for j, lay in enumerate([4, 8, 12, 16]):
            name = [p for p in glob.glob(f'{SAL}/*v{lay}.flac') if midi_of(p.split('/')[-1]) == midi][0].split('/')[-1][:-5]
            r = partials(f'{SAL}/{name}.flac', midi); m = partials(f'{model_dir}/{name}.wav', midi)
            n = min(len(r), len(m)); r, m = r[:n], m[:n]
            # partials too weak to measure in either recording do not count
            keep = (r[:, 1] > r[:, 1].max() - 60) & (m[:, 1] > m[:, 1].max() - 60)
            c = np.clip((r[:, 1] - m[:, 1]), -200, 200)
            pp = np.stack([m[keep, 0], c[keep]], 1)
            env = envelope(pp, grid)
            # normalise: corrected model partial power equals the uncorrected power
            gi = np.interp(np.log2(m[:, 0]), np.log2(grid), env)
            pw0 = np.sum(10 ** (m[:, 1] / 10)); pw1 = np.sum(10 ** ((m[:, 1] + gi) / 10))
            table[i, j] = np.clip(env - 10 * np.log10(pw1 / pw0), -18, 18)
    # smooth over neighbouring keys (a voicer evens out single notes)
    sm = np.zeros_like(table); na = np.array(notes, float)
    for i, x in enumerate(na):
        w = np.exp(-0.5 * ((na - x) / 2.5) ** 2); sm[i] = np.tensordot(w, table, 1) / w.sum()
    json.dump(dict(notes=notes, vels=[LAYERS[l] / 127 for l in [4, 8, 12, 16]], freqs=FREQS, db=sm.tolist(), raw=table.tolist()), open(out, 'w'))
    for i, midi in enumerate(notes):
        print(midi, ' '.join(f'{v:4.0f}' for v in sm[i, 1, ::2]))
