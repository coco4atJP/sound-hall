import os
WORK = os.environ.get('FIT_WORK', 'work')
import json, numpy as np, sys
res = json.load(open(f'{WORK}/decay_fit.json'))
midi = np.array([r[0] for r in res], float); P = np.log(np.array([r[1] for r in res])); C = np.array([r[2] for r in res])
def smooth(y, valid, width=7.5):
    out = []
    for m in midi:
        w = np.exp(-0.5 * ((midi - m) / width) ** 2) * valid / (1 + C / 300)
        # robust: drop the farthest point from local weighted median once
        mu = np.sum(w * y) / np.sum(w)
        r = np.abs(y - mu); w2 = w * (r < 2.5 * np.sqrt(np.sum(w * r * r) / np.sum(w)) + 1e-9)
        out.append(np.sum(w2 * y) / np.sum(w2))
    return np.array(out)
ok = np.ones_like(midi)
tre = (midi < 84).astype(float)
S = np.stack([smooth(P[:, 0], ok), smooth(P[:, 1], tre), smooth(P[:, 2], ok)], 1)
anchors = [21, 27, 33, 39, 45, 51, 57, 63, 69, 75, 81, 87, 93, 99, 105, 108]
out = {}
for i, name in enumerate(['bridge', 't60', 'hf']):
    out[name] = [(a, float(np.exp(np.interp(a, midi, S[:, i])))) for a in anchors]
json.dump(out, open(f'{WORK}/tables.json', 'w'))
for i, name in enumerate(['bridge', 't60', 'hf']):
    print(name, ' '.join(f"{a}:{v:.3g}" for a, v in out[name]))
