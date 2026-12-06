"""Fit per-key string decay (bridge loss rate, aftersound T60, hf loss) to measured recordings."""
import os
SAL = os.environ.get('SAL_DIR', 'work/sal')
WORK = os.environ.get('FIT_WORK', 'work')
import json, subprocess, sys, os, numpy as np, re
from multiprocessing import Pool
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import soundfile as sf
from fm import metrics
BIN = os.environ.get('FIT_LAB', 'target/release/examples/fit_lab')
R = json.load(open(f'{WORK}/fm_sal.json'))
TS = ['0.5', '1', '2', '3', '4', '6']
def target(midi):
    ks = [k for k in R if R[k]['midi'] == midi and re.search(r'v(8|12)$', k)]
    D = {t: np.nanmean([R[k]['D'][t] if R[k]['D'][t] is not None else np.nan for k in ks]) for t in TS}
    E = []
    for n in range(8):
        v = [R[k]['parts'][n]['early'] for k in ks if len(R[k]['parts']) > n and R[k]['parts'][n]['early'] is not None]
        E.append(np.mean(v) if v else np.nan)
    return D, E
def evaluate(midi, prm, tag):
    s, t60, hf = prm
    path = f'{WORK}/w_{midi}_{tag}.wav'
    subprocess.run([BIN], input=f'{path} {midi} 80 {s} {t60} {hf} - 7\n', text=True, check=True)
    x, sr = sf.read(path)
    m = metrics(x, sr, midi); m['D'] = {str(k): v for k, v in m['D'].items()}; return m
def cost(midi, m, D, E):
    c = 0.0
    floor = -42.0 if midi < 84 else -36.0
    for t in TS:
        r = D[t]; v = m['D'][t]
        if np.isnan(r) or r < floor: continue
        if v is None: v = -100
        w = 2.0 if t in ('0.5', '1') else 1.0
        c += w * min(abs(v - r), 20) ** 2
    for n, r in enumerate(E):
        if np.isnan(r) or n >= len(m['parts']) or m['parts'][n]['early'] is None: continue
        if midi >= 84 and n >= 3: break
        c += 0.25 * min(abs(m['parts'][n]['early'] - r), 20) ** 2
    return c
def fit(midi):
    D, E = target(midi)
    x = np.log(np.array([1.5, 20.0 * 2 ** (-(midi - 60) / 24), 4e-8]))
    lo = np.log([0.05, 0.8, 1e-10]); hi = np.log([30, 80, 1e-6])
    step = np.array([np.log(2.0)] * 3)
    best = cost(midi, evaluate(midi, np.exp(x), 'a'), D, E)
    for it in range(6):
        for i in range(3):
            for sgn in (1, -1):
                y = x.copy(); y[i] = np.clip(y[i] + sgn * step[i], lo[i], hi[i])
                c = cost(midi, evaluate(midi, np.exp(y), 'a'), D, E)
                if c < best:
                    best, x = c, y
                    break
        step *= 0.6
    m = evaluate(midi, np.exp(x), 'a')
    return midi, list(np.exp(x)), best, {t: m['D'][t] for t in TS}, {t: D[t] for t in TS}
if __name__ == '__main__':
    notes = sorted({v['midi'] for v in R.values()})
    with Pool(4) as p:
        res = p.map(fit, notes)
    json.dump(res, open(f'{WORK}/decay_fit.json', 'w'))
    for midi, prm, c, md, rd in res:
        print(f"{midi:3d} sig {prm[0]:6.2f} t60 {prm[1]:6.1f} hf {prm[2]:.1e} cost {c:7.0f} | " +
              ' '.join(f"{rd[t]:4.0f}/{md[t] if md[t] is not None else -99:4.0f}" for t in TS))
