import os
SAL = os.environ.get('SAL_DIR', 'work/sal')
WORK = os.environ.get('FIT_WORK', 'work')
import soundfile as sf, numpy as np, sys, re
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__))); from fm import midi_of
def sub(p, midi):
    x,sr=sf.read(p,always_2d=True); x=x.mean(1); o=np.argmax(np.abs(x)>np.abs(x).max()*0.02); s=x[o:o+int(0.08*sr)]
    P=np.abs(np.fft.rfft(s*np.hanning(len(s)),1<<16))**2; F=np.fft.rfftfreq(1<<16,1/sr)
    f0=440*2**((midi-69)/12); m=(F>70)&(F<min(0.7*f0,1500))
    return 10*np.log10(P[m].sum()/P.sum())
if __name__=="__main__":
 for v in [8,16]:
  for n in ['C3','C4','C5','C6','D#6','A6','C7','F#7','C8']:
   r=sub(f'{SAL}/{n}v{v}.flac',midi_of(n)); m=sub(f'{sys.argv[1]}/{n}v{v}.wav',midi_of(n))
   print(f'{n}v{v} energy below the fundamental (first 80 ms) re total: recording {r:6.1f} dB, model {m:6.1f} dB')
