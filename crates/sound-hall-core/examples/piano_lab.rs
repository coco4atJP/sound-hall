//! Piano listening & analysis lab.
//!
//! ```text
//! cargo run --release -p sound-hall-core --example piano_lab -- analyze [program]
//! cargo run --release -p sound-hall-core --example piano_lab -- render <out_dir> [program]
//! ```
//!
//! `analyze` prints per-note attack, decay and spectral metrics of the dry piano voice;
//! `render` writes a set of reference phrases (single notes across the keyboard, a pedalled
//! chord progression, a fast forte passage, a soft melody) as 16-bit WAV files so model
//! changes can be compared by ear.

use std::f32::consts::PI;
use std::fs::File;
use std::io::BufWriter;

use sound_hall_core::piano::{NoteParams, PianoNote, PianoVoicing};
use sound_hall_core::{get_preset, write_wav_i16, SoundHallEngine, SynthEngineKind};

const SR: f32 = 44100.0;

/// (time seconds, kind, note/cc, value); kind 0 = note on, 1 = note off, 2 = CC.
type Ev = (f32, u8, u8, u8);

fn render_events(program: u8, events: &[Ev], secs: f32, dry: bool) -> Vec<f32> {
    let mut engine = SoundHallEngine::new(SR);
    if dry {
        engine.set_reverb_mix(0.0);
        engine.set_chorus_mix(0.0);
    }
    engine.program_change(0, program);
    let mut evs = events.to_vec();
    evs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let total = (secs * SR) as usize;
    let mut out = vec![0.0_f32; total * 2];
    let mut pos = 0usize;
    let mut ei = 0usize;
    while pos < total {
        while ei < evs.len() && (evs[ei].0 * SR) as usize <= pos {
            let (_, kind, a, b) = evs[ei];
            match kind {
                0 => engine.note_on(0, a, b),
                1 => engine.note_off(0, a),
                _ => engine.control_change(0, a, b),
            }
            ei += 1;
        }
        let next = if ei < evs.len() {
            ((evs[ei].0 * SR) as usize).clamp(pos + 1, total)
        } else {
            total
        };
        let n = (next - pos).min(256);
        engine.render_stereo(&mut out[pos * 2..(pos + n) * 2]);
        pos += n;
    }
    out
}

fn mono(st: &[f32]) -> Vec<f32> {
    st.chunks(2).map(|c| 0.5 * (c[0] + c[1])).collect()
}

fn rms_db(x: &[f32]) -> f32 {
    let e = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    10.0 * e.max(1e-20).log10()
}

/// Hann-windowed DFT magnitude (dB) at frequency `f` over `x`.
fn dft_db(x: &[f32], f: f32) -> f32 {
    let n = x.len() as f32;
    let (mut re, mut im) = (0.0_f64, 0.0_f64);
    for (i, &v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f32 / n).cos();
        let ph = 2.0 * std::f64::consts::PI * f as f64 * i as f64 / SR as f64;
        re += (v * w) as f64 * ph.cos();
        im += (v * w) as f64 * ph.sin();
    }
    let mag = (re * re + im * im).sqrt() / (n as f64 * 0.25);
    20.0 * (mag.max(1e-12) as f32).log10()
}

/// Strongest DFT peak within ±`span` (ratio) of `f`.
fn peak_db(x: &[f32], f: f32, span: f32) -> (f32, f32) {
    let mut best = (-300.0_f32, f);
    let steps = 24;
    for k in 0..=steps {
        let ff = f * (1.0 - span + 2.0 * span * k as f32 / steps as f32);
        let d = dft_db(x, ff);
        if d > best.0 {
            best = (d, ff);
        }
    }
    best
}

fn centroid(x: &[f32]) -> f32 {
    // Coarse spectral centroid from a 1/6-octave DFT scan (50 Hz .. 12 kHz)
    let (mut num, mut den) = (0.0_f32, 0.0_f32);
    let mut f = 50.0_f32;
    while f < 12000.0 {
        let p = 10.0_f32.powf(dft_db(x, f) / 10.0);
        num += f * p;
        den += p;
        f *= 2.0_f32.powf(1.0 / 6.0);
    }
    num / den.max(1e-20)
}

fn hz(note: u8) -> f32 {
    440.0 * 2.0_f32.powf((note as f32 - 69.0) / 12.0)
}

fn analyze(program: u8) {
    println!("program {program}: note vel | peak@ms | dB@0.5s 1s 3s 6s (re 50ms window) | centroid 0.1s/1.5s Hz | abs dB | partials 2..10 dB re P1 @10-70ms");
    for &note in &[21u8, 33, 45, 57, 60, 72, 84, 96, 108] {
        for &vel in &[30u8, 80, 125] {
            let secs = 7.0;
            let st = render_events(
                program,
                &[(0.0, 0, note, vel), (6.5, 1, note, 0)],
                secs,
                true,
            );
            let m = mono(&st);
            let w = (0.05 * SR) as usize;
            let lvl = |t: f32| {
                let s = (t * SR) as usize;
                rms_db(&m[s..(s + w).min(m.len())])
            };
            let peak_i = m
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap())
                .map(|p| p.0)
                .unwrap_or(0);
            let ref_db = lvl(0.0).max(lvl(0.05));
            let seg = &m[(0.01 * SR) as usize..(0.07 * SR) as usize];
            let f0 = hz(note);
            let (p1, f1) = peak_db(seg, f0, 0.03);
            let mut parts = String::new();
            for n in 2..=10u32 {
                let f = f1 * n as f32;
                if f > 16000.0 {
                    break;
                }
                let (p, _) = peak_db(seg, f, 0.04);
                parts.push_str(&format!("{:>5.0}", p - p1));
            }
            let c1 = centroid(&m[(0.08 * SR) as usize..(0.18 * SR) as usize]);
            let c2 = centroid(&m[(1.5 * SR) as usize..(1.6 * SR) as usize]);
            println!(
                "{note:>3} {vel:>3} | {:>5.1} | {:>6.1} {:>6.1} {:>6.1} {:>6.1} | {:>6.0}/{:>6.0} | {:>5.1} |{parts}",
                peak_i as f32 / SR * 1000.0,
                lvl(0.5) - ref_db,
                lvl(1.0) - ref_db,
                lvl(3.0) - ref_db,
                lvl(6.0) - ref_db,
                c1,
                c2,
                ref_db
            );
        }
    }
}

fn write(path: &str, st: &[f32]) {
    let f = File::create(path).expect("create wav");
    let mut w = BufWriter::new(f);
    write_wav_i16(&mut w, SR as u32, 2, st, false).expect("write wav");
    println!("wrote {path}");
}

fn note_ev(ev: &mut Vec<Ev>, t: f32, note: u8, vel: u8, dur: f32) {
    ev.push((t, 0, note, vel));
    ev.push((t + dur, 1, note, 0));
}

fn render(dir: &str, program: u8) {
    // 1. Single notes across the keyboard at p / mf / ff, each held 3 s.
    let mut ev = Vec::new();
    let mut t = 0.2;
    for &note in &[21u8, 36, 48, 60, 72, 84, 96] {
        for &vel in &[40u8, 85, 122] {
            note_ev(&mut ev, t, note, vel, 2.6);
            t += 3.0;
        }
    }
    write(
        &format!("{dir}/1_single_notes.wav"),
        &render_events(program, &ev, t + 1.0, false),
    );

    // 2. Pedalled ballad progression: Cmaj7 - Am7 - Dm9 - G13 - Cmaj9
    let mut ev = Vec::new();
    let chords: [(&[u8], &[u8]); 5] = [
        (&[36, 48], &[64, 67, 71, 76]),
        (&[33, 45], &[60, 64, 67, 72]),
        (&[38, 50], &[60, 65, 69, 76]),
        (&[31, 43], &[59, 64, 65, 69]),
        (&[36, 48], &[62, 64, 67, 71, 76]),
    ];
    let mut t = 0.2;
    for (i, (bass, upper)) in chords.iter().enumerate() {
        ev.push((t - 0.05, 2, 64, 0));
        ev.push((t + 0.08, 2, 64, 127));
        for &n in bass.iter() {
            note_ev(&mut ev, t, n, 78, 0.6);
        }
        for (k, &n) in upper.iter().enumerate() {
            note_ev(
                &mut ev,
                t + 0.18 + k as f32 * 0.12,
                n,
                62 + (k as u8 * 4),
                0.4,
            );
        }
        // Melody above
        let mel = [79u8, 76, 77, 74, 79][i];
        note_ev(&mut ev, t + 1.0, mel, 88, 0.9);
        note_ev(&mut ev, t + 1.6, mel - 2, 72, 0.6);
        t += 2.4;
    }
    ev.push((t + 2.8, 2, 64, 0));
    write(
        &format!("{dir}/2_pedal_ballad.wav"),
        &render_events(program, &ev, t + 4.0, false),
    );

    // 3. Fast forte passage: rising arpeggio in octaves and descending scale.
    let mut ev = Vec::new();
    let mut t = 0.2;
    let arp = [48u8, 52, 55, 60, 64, 67, 72, 76, 79, 84];
    for &n in &arp {
        note_ev(&mut ev, t, n, 112, 0.11);
        note_ev(&mut ev, t, n - 12, 104, 0.11);
        t += 0.1;
    }
    let scale = [
        86u8, 84, 83, 81, 79, 77, 76, 74, 72, 71, 69, 67, 65, 64, 62, 60,
    ];
    for &n in &scale {
        note_ev(&mut ev, t, n, 100, 0.08);
        t += 0.075;
    }
    note_ev(&mut ev, t + 0.05, 36, 125, 1.6);
    note_ev(&mut ev, t + 0.05, 48, 120, 1.6);
    for &n in &[60u8, 64, 67, 72] {
        note_ev(&mut ev, t + 0.05, n, 118, 1.6);
    }
    write(
        &format!("{dir}/3_forte_passage.wav"),
        &render_events(program, &ev, t + 3.0, false),
    );

    // 4. Soft melody with left-hand accompaniment, no pedal.
    let mut ev = Vec::new();
    let mel: [(u8, f32); 12] = [
        (76, 0.5),
        (74, 0.5),
        (72, 0.5),
        (74, 0.5),
        (76, 0.5),
        (76, 0.5),
        (76, 1.0),
        (74, 0.5),
        (74, 0.5),
        (74, 1.0),
        (76, 0.5),
        (79, 1.0),
    ];
    let mut t = 0.3;
    for (i, &(n, d)) in mel.iter().enumerate() {
        note_ev(&mut ev, t, n, 50 + (i % 3) as u8 * 6, d * 0.95);
        let lh = if i < 6 {
            [48u8, 55, 64]
        } else {
            [43u8, 55, 62]
        };
        note_ev(&mut ev, t, lh[i % 3], 38, d * 0.9);
        t += d;
    }
    write(
        &format!("{dir}/4_soft_melody.wav"),
        &render_events(program, &ev, t + 2.5, false),
    );
}

/// Dry bridge force of one key (no soundboard): hammer contact and partial levels.
fn probe(program: u8) {
    let SynthEngineKind::HammeredString(hp) = get_preset(program).patch else {
        eprintln!("program {program} is not a piano");
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    println!("note vel | modes | F_peak N | contact ms | rms dB | partials 1..10 dB re max @0-60ms | modes@1s");
    for &note in &[21u8, 33, 45, 60, 72, 84, 96, 108] {
        for &vel in &[30u8, 80, 125] {
            let p = NoteParams::new(note, vel as f32 / 127.0, &voicing, SR);
            let f0 = p.f0;
            let b = p.inharm;
            let mut n = PianoNote::new(p, SR);
            let modes0 = n.mode_count();
            let out: Vec<f32> = (0..(1.0 * SR) as usize).map(|_| n.tick(1.0)).collect();
            let (fp, ct) = n.hammer_contact();
            let seg = &out[..(0.06 * SR) as usize];
            let mut parts = Vec::new();
            for k in 1..=10u32 {
                let kf = k as f32;
                let f = kf * f0 * (1.0 + b * kf * kf).sqrt();
                if f > 15000.0 {
                    break;
                }
                parts.push(peak_db(seg, f, 0.01).0);
            }
            let mx = parts.iter().cloned().fold(-300.0, f32::max);
            let ps: String = parts.iter().map(|p| format!("{:>5.0}", p - mx)).collect();
            let at = |t: f32| rms_db(&out[(t * SR) as usize..((t + 0.05) * SR) as usize]);
            println!(
                "{note:>3} {vel:>3} | {modes0:>4} | {fp:>7.1} | {:>5.2} | {:>6.1} |{ps} | {} | {:>6.1} {:>6.1}",
                ct * 1000.0,
                rms_db(seg),
                n.mode_count(),
                at(0.45) - at(0.0),
                at(0.9) - at(0.0),
            );
        }
    }
}

/// Soundboard response: third-octave average gain and time to decay 30 dB per band.
fn ir_report() {
    let irs = sound_hall_core::piano::soundboard::soundboard_irs(SR);
    let (l, r) = (irs[1].0.clone(), irs[1].1.clone());
    for f in [2096.0_f32, 2099.0, 2101.0, 2103.0, 2105.0, 2107.0, 2110.0] {
        println!(
            "H({f}) L {:.1} R {:.1}",
            dft_db_raw(&l, f),
            dft_db_raw(&r, f)
        );
    }
    for f in [262.0_f32, 1046.0, 2103.0, 4186.0] {
        let mut b = sound_hall_core::piano::Soundboard::new(SR);
        let n = (1.5 * SR) as usize;
        let mut ol = Vec::with_capacity(n);
        let mut or = Vec::with_capacity(n);
        for i in 0..n {
            let x = (2.0 * PI * f * i as f32 / SR).sin();
            let (a, c) = b.process(&[0.0, x, 0.0, 0.0]);
            ol.push(a);
            or.push(c);
        }
        let s0 = (1.0 * SR) as usize;
        println!(
            "sine {f}: L {:.1} R {:.1} dB",
            rms_db(&ol[s0..]) + 3.0,
            rms_db(&or[s0..]) + 3.0
        );
    }
    println!("band Hz | L dB | R dB | target dB | T30 L ms");
    let mut f = 31.5_f32;
    while f < 16000.0 {
        let mut el = 0.0;
        let mut er = 0.0;
        let steps = 12;
        for k in 0..steps {
            let ff = f * 2.0_f32.powf((k as f32 / steps as f32 - 0.5) / 3.0);
            el += 10.0_f32.powf(dft_db_raw(&l, ff) / 10.0);
            er += 10.0_f32.powf(dft_db_raw(&r, ff) / 10.0);
        }
        // Band decay: energy envelope of a 1/3-octave filtered IR via short DFT frames
        let frame = ((4.0 / f).max(0.004) * SR) as usize;
        let mut t30 = 0.0;
        let e0 = dft_db_raw(&l[..frame.min(l.len())], f);
        let mut t = 0;
        while t + frame < l.len() {
            if dft_db_raw(&l[t..t + frame], f) < e0 - 30.0 {
                t30 = t as f32 / SR * 1000.0;
                break;
            }
            t += frame / 2;
        }
        println!(
            "{f:>7.0} | {:>5.1} | {:>5.1} | {:>5.1} | {t30:>6.0}",
            10.0 * (el / steps as f32).log10(),
            10.0 * (er / steps as f32).log10(),
            20.0 * sound_hall_core::piano::soundboard::radiation_target(f).log10()
        );
        f *= 2.0_f32.powf(1.0 / 3.0);
    }
}

/// Unwindowed DFT magnitude (dB) of `x` at `f`.
fn dft_db_raw(x: &[f32], f: f32) -> f32 {
    let (mut re, mut im) = (0.0_f64, 0.0_f64);
    for (i, &v) in x.iter().enumerate() {
        let ph = 2.0 * std::f64::consts::PI * f as f64 * i as f64 / SR as f64;
        re += v as f64 * ph.cos();
        im += v as f64 * ph.sin();
    }
    10.0 * ((re * re + im * im).max(1e-30) as f32).log10()
}

fn trace(note: u8, vel: u8) {
    let preset = get_preset(0);
    let mut v = sound_hall_core::synth::voice::Voice::new(0, note, vel, preset, SR, 1, 0.3, 0.0);
    let mut board = sound_hall_core::piano::Soundboard::new(SR);
    let mut bo = Vec::new();
    let vo: Vec<f32> = (0..(1.0 * SR) as usize)
        .map(|_| {
            let (l, r) = v.render_sample(SR, 1.0, 0.0, 1.0);
            let (a, b) = board.process(&[0.0, 0.5 * (l + r), 0.0, 0.0]);
            bo.push(0.5 * (a + b));
            l
        })
        .collect();
    for k in 0..3 {
        let a = (k as f32 * 0.2 * SR) as usize;
        let seg = &bo[a..a + (0.05 * SR) as usize];
        println!(
            "board t={:.1}s rms {:>6.1} P1 {:>6.1}",
            k as f32 * 0.2,
            rms_db(seg),
            peak_db(seg, hz(note), 0.01).0
        );
    }
    for k in 0..5 {
        let a = (k as f32 * 0.2 * SR) as usize;
        let seg = &vo[a..a + (0.05 * SR) as usize];
        println!(
            "voice t={:.1}s rms {:>6.1} P1 {:>6.1}",
            k as f32 * 0.2,
            rms_db(seg),
            peak_db(seg, hz(note), 0.01).0
        );
    }
    let st = render_events(0, &[(0.0, 0, note, vel)], 1.0, true);
    let m = mono(&st);
    let seg = &m[(0.08 * SR) as usize..(0.18 * SR) as usize];
    let mut line = String::new();
    let mut f = 40.0_f32;
    while f < 8000.0 {
        line.push_str(&format!("{f:.0}:{:.0} ", dft_db(seg, f)));
        f *= 2.0_f32.powf(0.5);
    }
    println!("spectrum 0.08-0.18s: {line}");
    let f0 = hz(note);
    for k in 0..10 {
        let a = (k as f32 * 0.1 * SR) as usize;
        let seg = &m[a..a + (0.05 * SR) as usize];
        println!(
            "t={:.1}s rms {:>6.1} P1 {:>6.1} P2 {:>6.1} 100Hz {:>6.1}",
            k as f32 * 0.1,
            rms_db(seg),
            peak_db(seg, f0, 0.01).0,
            peak_db(seg, 2.0 * f0, 0.02).0,
            dft_db(seg, 100.0)
        );
    }
}

/// Level of the phantom-partial component relative to the whole dry note.
fn phantom(note: u8, vel: u8) {
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    let p = NoteParams::new(note, vel as f32 / 127.0, &voicing, SR);
    println!("unit gain {:e}", p.phantom_gain);
    let render = |g: f32| -> Vec<f32> {
        let mut q = p.clone();
        q.phantom_gain = g;
        let mut n = PianoNote::new(q, SR);
        (0..(0.5 * SR) as usize).map(|_| n.tick(1.0)).collect()
    };
    let base = render(0.0);
    for g in [1e-4_f32, 1e-3, 1e-2, 1e-1] {
        let with = render(g * p.phantom_gain);
        let d: Vec<f32> = with.iter().zip(&base).map(|(a, b)| a - b).collect();
        println!(
            "K {g:e}: phantom {:.1} dB re note",
            rms_db(&d) - rms_db(&base)
        );
    }
}

/// Real-time factor of the engine with a dense pedalled piano texture.
fn bench() {
    let mut e = SoundHallEngine::new(SR);
    e.program_change(0, 0);
    e.control_change(0, 64, 127);
    let block = 256usize;
    let mut buf = vec![0.0_f32; block * 2];
    let secs = 10.0;
    let blocks = (secs * SR) as usize / block;
    let start = std::time::Instant::now();
    let mut held = 0usize;
    for b in 0..blocks {
        // A new note every ~70 ms across the keyboard, keeping ~24+ voices sounding.
        if b % 12 == 0 {
            let note = 28 + ((held * 7) % 72) as u8;
            e.note_on(0, note, 60 + (held % 50) as u8);
            if held >= 6 {
                e.note_off(0, 28 + (((held - 6) * 7) % 72) as u8);
            }
            held += 1;
        }
        e.render_stereo(&mut buf);
    }
    let el = start.elapsed().as_secs_f32();
    println!(
        "rendered {secs} s in {el:.2} s: {:.1}x real time, {} voices active",
        secs / el,
        e.active_voice_count()
    );

    // Fixed cost: one long bass note keeps the board and sympathetic strings running.
    let mut e = SoundHallEngine::new(SR);
    e.program_change(0, 0);
    e.control_change(0, 64, 127);
    e.note_on(0, 24, 100);
    let start = std::time::Instant::now();
    for _ in 0..blocks {
        e.render_stereo(&mut buf);
    }
    let el = start.elapsed().as_secs_f32();
    println!("one note + board: {:.1}x real time", secs / el);
    let mut n = PianoNote::new(
        NoteParams::new(
            24,
            0.8,
            &PianoVoicing::from_params(match &get_preset(0).patch {
                SynthEngineKind::HammeredString(h) => h,
                _ => unreachable!(),
            }),
            SR,
        ),
        SR,
    );
    let start = std::time::Instant::now();
    let mut acc = 0.0;
    for _ in 0..(secs * SR) as usize {
        acc += n.tick(1.0);
    }
    let el = start.elapsed().as_secs_f32();
    println!(
        "one dry note alone: {:.1}x real time ({acc:.1}), {} modes left",
        secs / el,
        n.mode_count()
    );
}

/// Dry partial spectrum of the first 60 ms, every partial up to 18 kHz.
fn spectrum(note: u8, vel: u8) {
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    let p = NoteParams::new(note, vel as f32 / 127.0, &voicing, SR);
    let (f0, b) = (p.f0, p.inharm);
    let mut n = PianoNote::new(p, SR);
    let out: Vec<f32> = (0..(0.06 * SR) as usize).map(|_| n.tick(1.0)).collect();
    let mut levels = Vec::new();
    let mut k = 1u32;
    loop {
        let kf = k as f32;
        let f = kf * f0 * (1.0 + b * kf * kf).sqrt();
        if f > 18000.0 || k > 80 {
            break;
        }
        levels.push((k, f, peak_db(&out, f, 0.004).0));
        k += 1;
    }
    let top = levels.iter().map(|l| l.2).fold(-200.0_f32, f32::max);
    for chunk in levels.chunks(10) {
        let line: Vec<String> = chunk
            .iter()
            .map(|(k, f, l)| format!("{k}:{:.0}@{:.1}k", l - top, f / 1000.0))
            .collect();
        println!("{}", line.join(" "));
    }
}

/// Level of the action noises (keybed thump, knock) relative to the string sound.
fn knock(vel: u8) {
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    for note in [21u8, 48, 60, 72, 84, 96] {
        let p = NoteParams::new(note, vel as f32 / 127.0, &voicing, SR);
        let render = |m: f32| -> Vec<f32> {
            let mut q = p.clone();
            q.mechanics = m;
            let mut n = PianoNote::new(q, SR);
            (0..(0.05 * SR) as usize).map(|_| n.tick(1.0)).collect()
        };
        let base = render(0.0);
        let with = render(p.mechanics);
        let d: Vec<f32> = with.iter().zip(&base).map(|(a, b)| a - b).collect();
        println!(
            "note {note} vel {vel}: action noise {:.1} dB re string (first 50 ms)",
            rms_db(&d) - rms_db(&base)
        );
    }
}

/// Short-term loudness of every preset as in the loudness-balance test.
fn levels() {
    let mut all = Vec::new();
    for prog in 0..128u8 {
        let (lo, hi) = get_preset(prog).pitch_range;
        let note = if (lo..=hi).contains(&60) {
            60
        } else {
            ((lo as u16 + hi as u16) / 2) as u8
        };
        let mut e = SoundHallEngine::new(SR);
        e.set_reverb_mix(0.0);
        e.set_chorus_mix(0.0);
        e.program_change(0, prog);
        e.note_on(0, note, 100);
        let mut buf = vec![0.0_f32; (0.6 * SR) as usize * 2];
        e.render_stereo(&mut buf);
        let win = 8820;
        let mut best = 0.0_f32;
        let mut i = 0;
        while i + win <= buf.len() {
            let r = (buf[i..i + win].iter().map(|x| x * x).sum::<f32>() / win as f32).sqrt();
            best = best.max(r);
            i += win / 4;
        }
        all.push((prog, 20.0 * best.max(1e-9).log10()));
    }
    let mut s: Vec<f32> = all.iter().map(|a| a.1).collect();
    s.sort_by(f32::total_cmp);
    let med = s[s.len() / 2];
    println!("median {med:.1}");
    for (p, l) in &all[..8] {
        println!("prog {p}: {l:.1} ({:+.1})", l - med);
    }
}

/// Per-partial decay of the dry strings of one key.
fn partial_decay(note: u8, vel: u8) {
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    let p = NoteParams::new(note, vel as f32 / 127.0, &voicing, SR);
    let (f0, b) = (p.f0, p.inharm);
    println!(
        "f0 {f0:.2} T60 {:.1} bridge loss {:.2}/s",
        p.t60_f0, p.bridge_sigma
    );
    let mut n = PianoNote::new(p, SR);
    let mut out: Vec<f32> = (0..(0.04 * SR) as usize).map(|_| n.tick(1.0)).collect();
    let mut ms = n.modes();
    ms.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    for m in ms.iter().take(12) {
        println!(
            "  mode {:>8.2} Hz  sigma {:>6.3}/s  (T60 {:>5.1}s)  out {:.3e}",
            m.0,
            m.1,
            6.9078 / m.1,
            m.2 * m.3
        );
    }
    out.extend((0..(7.96 * SR) as usize).map(|_| n.tick(1.0)));
    for k in 1..=8u32 {
        let kf = k as f32;
        let f = kf * f0 * (1.0 + b * kf * kf).sqrt();
        let mut line = format!("partial {k} {f:>7.1} Hz:");
        for t in [0.05_f32, 0.5, 1.0, 2.0, 3.0, 5.0, 7.0] {
            let a = (t * SR) as usize;
            let seg = &out[a..a + (0.3 * SR) as usize];
            line.push_str(&format!(" {:>6.1}", peak_db(seg, f, 0.002).0));
        }
        println!("{line}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("analyze") => analyze(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0)),
        Some("ir") => ir_report(),
        Some("levels") => levels(),
        Some("knock") => knock(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(80)),
        Some("spectrum") => spectrum(
            args.get(1).and_then(|s| s.parse().ok()).unwrap_or(60),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(80),
        ),
        Some("bench") => bench(),
        Some("phantom") => phantom(
            args.get(1).and_then(|s| s.parse().ok()).unwrap_or(21),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(125),
        ),
        Some("decay") => partial_decay(
            args.get(1).and_then(|s| s.parse().ok()).unwrap_or(60),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(80),
        ),
        Some("trace") => trace(
            args.get(1).and_then(|s| s.parse().ok()).unwrap_or(60),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(80),
        ),
        Some("probe") => probe(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0)),
        Some("render") => render(
            args.get(1).map(String::as_str).unwrap_or("."),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0),
        ),
        _ => eprintln!("usage: piano_lab analyze [program] | render <out_dir> [program]"),
    }
}
