//! Fitting helper: renders the strings of one key (no soundboard) under absolute overrides.
//! Reads jobs from stdin, one per line:
//! `<out.wav> <note> <vel 0-127> <bridge_sigma 1/s> <t60_s> <hf_loss> <detune_scale> [seconds]`
//! A value of `-` keeps the built-in table value.
use sound_hall_core::piano::{NoteParams, PianoNote, PianoVoicing};
use sound_hall_core::{get_preset, write_wav_i16, SynthEngineKind};
use std::fs::File;
use std::io::{BufRead, BufWriter};
const SR: f32 = 44100.0;
fn main() {
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let a: Vec<&str> = line.split_whitespace().collect();
        if a.len() < 7 {
            continue;
        }
        let num = |i: usize| a.get(i).and_then(|s| s.parse::<f32>().ok());
        let note: u8 = a[1].parse().unwrap();
        let vel = num(2).unwrap();
        let mut p = NoteParams::new(note, vel / 127.0, &voicing, SR);
        if let Some(t) = num(4) {
            p.t60_f0 = t;
        }
        if let Some(b) = num(3) {
            p.bridge_sigma = b;
        }
        if let Some(h) = num(5) {
            p.hf_loss = h;
        }
        if let Some(d) = num(6) {
            for c in &mut p.detune_cents {
                *c *= d;
            }
        }
        let secs = num(7).unwrap_or(7.0);
        let mut n = PianoNote::new(p, SR);
        let out: Vec<f32> = (0..(secs * SR) as usize).map(|_| n.tick(1.0)).collect();
        let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-9);
        let out: Vec<f32> = out.iter().map(|v| v * 0.5 / peak).collect();
        let mut w = BufWriter::new(File::create(a[0]).unwrap());
        write_wav_i16(&mut w, SR as u32, 1, &out, false).unwrap();
    }
}
