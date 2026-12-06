# piano-fit

Offline tools that fit the piano model to recordings of a real grand. Nothing here runs in the
synthesizer; their output is the data in `crates/sound-hall-core/src/piano/params.rs`
(decay and inharmonicity tables), `piano/measured.rs` (spectral balance) and
`piano/note.rs` (`body_knock_gain`).

Reference: Salamander Grand Piano V3 by Alexander Holm, CC-BY 3.0, distributed at
github.com/sfzinstruments/SalamanderGrandPiano (`Samples/*.flac`, layers v4, v8, v12, v16 of
every sampled key). The samples are not part of this repository.

Python 3 with numpy and soundfile. Set `SAL_DIR` to the folder of the samples and
`FIT_WORK` to a scratch folder; build `fit_lab` and `note_wav` with
`cargo build --release --examples`.

1. `fm.py $FIT_WORK/fm_sal.json $SAL_DIR/*.flac` measures every recording: level after
   0.5–6 s, inharmonicity, attack level and early decay rate of the first partials.
2. `fit_decay.py` fits, key by key, the bridge loss, aftersound T60 and high-frequency loss of
   the dry strings (rendered by `fit_lab`) to those measurements; `smooth.py` smooths the
   fits over neighbouring keys into the tables. Above C6 the recorded tails are room sound, so
   the aftersound there follows the fitted early decay and the published trend.
3. `render_set.sh target/release/examples/note_wav <dir>` renders the model at the sampled
   keys and layers; `spec_fit.py <dir> <out.json>` measures each partial's level in the first
   120 ms of recording and model and derives the smoothed, power-preserving correction;
   `gen_spectrum.py <table.json> crates/sound-hall-core/src/piano/measured.rs` writes it.
   Repeat with the corrected model and add 0.8× the residual to the table until it settles
   (two rounds took the error from about 7 dB to about 2 dB per partial).
4. `knock.py <dir>` compares the energy below the fundamental in the first 80 ms (the body
   knock) per register.
