//! Renders single notes through the full engine to WAV for analysis.
//! `note_wav <out.wav> <program> <note> <vel> <hold_s> <total_s> [dry]`
use sound_hall_core::{write_wav_i16, SoundHallEngine};
use std::fs::File;
use std::io::BufWriter;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let sr = 44100.0_f32;
    let program: u8 = a[1].parse().unwrap();
    let note: u8 = a[2].parse().unwrap();
    let vel: u8 = a[3].parse().unwrap();
    let hold: f32 = a[4].parse().unwrap();
    let total: f32 = a[5].parse().unwrap();
    let dry = a.get(6).map(|s| s == "dry").unwrap_or(false);
    let mut e = SoundHallEngine::new(sr);
    if dry {
        e.set_reverb_mix(0.0);
        e.set_chorus_mix(0.0);
    }
    e.program_change(0, program);
    let n = (total * sr) as usize;
    let off = (hold * sr) as usize;
    let mut out = vec![0.0f32; n * 2];
    e.note_on(0, note, vel);
    let mut pos = 0;
    while pos < n {
        if pos == off {
            e.note_off(0, note);
        }
        let end = if pos < off {
            off.min(pos + 256)
        } else {
            (pos + 256).min(n)
        };
        e.render_stereo(&mut out[pos * 2..end * 2]);
        pos = end;
    }
    let mut w = BufWriter::new(File::create(&a[0]).unwrap());
    write_wav_i16(&mut w, sr as u32, 2, &out, false).unwrap();
}
