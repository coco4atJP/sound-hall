"""Fast piano-note metrics: rms decay curve, inharmonicity, per-partial attack level and early decay."""
import numpy as np, soundfile as sf, json, sys, re
NAMES={'C':0,'C#':1,'D':2,'D#':3,'E':4,'F':5,'F#':6,'G':7,'G#':8,'A':9,'A#':10,'B':11}
TD=[0.5,1,2,3,4,6]
def midi_of(name):
    m=re.match(r'([A-G]#?)(\d)',name); return 12*(int(m.group(2))+1)+NAMES[m.group(1)]
def metrics(x,sr,midi,npart=12):
    a=np.abs(x); o=np.argmax(a>a.max()*0.02); x=x[o:]
    P=lambda t0,t1: np.mean(x[int(t0*sr):int(t1*sr)]**2)+1e-20
    ref=max(P(0,0.05),P(0.05,0.1))
    D={t:(10*np.log10(P(t,t+0.05)/ref) if (t+0.05)*sr<len(x) else None) for t in TD}
    f0n=440*2**((midi-69)/12)
    seg=x[int(0.05*sr):int(1.05*sr)]; N=1<<19
    S=np.abs(np.fft.rfft(seg*np.hanning(len(seg)),N)); fr=np.fft.rfftfreq(N,1/sr)
    def peak(f,span):
        m=(fr>f*(1-span))&(fr<f*(1+span))
        if not m.any(): return None
        j=np.flatnonzero(m)[np.argmax(S[m])]; return fr[j]
    f1=peak(f0n,0.03); B=0.0; fs=[]
    for n in range(1,npart+1):
        g=n*f1*np.sqrt(1+B*n*n)
        if g>min(16000,0.45*sr): break
        f=peak(g,0.012/np.sqrt(n)+0.004); fs.append(f)
        if n>=3:
            ns=np.arange(1,n+1); y=(np.array(fs)/(ns*f1))**2
            A=np.vstack([ns**2-1,np.ones(n)]).T; B=max(0.0,np.linalg.lstsq(A,y-1,rcond=None)[0][0])
    # STFT envelopes
    W=4096; hop=int(0.02*sr); L=min(len(x),int(3.2*sr)); win=np.hanning(W)
    idx=np.arange(0,L-W,hop); fr2=np.fft.rfftfreq(W,1/sr)
    M=np.abs(np.fft.rfft(np.stack([x[i:i+W]*win for i in idx]),axis=1))
    t=(idx+W/2)/sr
    parts=[]
    for n,f in enumerate(fs,1):
        k=int(round(f*W/sr)); e=20*np.log10(M[:,max(k-2,0):k+3].max(1)+1e-12)
        a0=float(e[t<0.15].max()); m=(t>=0.15)&(t<=1.0)
        sl=float(np.polyfit(t[m],e[m],1)[0]) if m.sum()>4 else None
        parts.append(dict(n=n,f=float(f),a0=a0,early=sl))
    return dict(midi=midi,f1=float(f1),B=float(B),D=D,parts=parts)
if __name__=='__main__':
    out={}
    for p in sys.argv[2:]:
        name=p.split('/')[-1].rsplit('.',1)[0]
        mm=re.match(r'([A-G]#?\d)v(\d+)',name)
        midi=midi_of(mm.group(1)) if mm else int(re.search(r'n(\d+)',name).group(1))
        x,sr=sf.read(p,always_2d=True); out[name]=metrics(x.mean(1),sr,midi)
    json.dump(out,open(sys.argv[1],'w'))
