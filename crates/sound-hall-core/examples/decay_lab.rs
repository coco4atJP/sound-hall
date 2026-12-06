//! Experiment: string-only decay curves under parameter overrides.
//! `decay_lab <t60_scale> <prompt_scale> <detune_scale> [vel]`
use sound_hall_core::piano::{NoteParams, PianoNote, PianoVoicing};
use sound_hall_core::{get_preset, SynthEngineKind};
const SR: f32 = 44100.0;
fn rms_db(x: &[f32]) -> f32 {
    let e = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    10.0 * e.max(1e-20).log10()
}
fn main() {
    let a: Vec<f32> = std::env::args()
        .skip(1)
        .map(|s| s.parse().unwrap())
        .collect();
    let (ts, ps, ds) = (a[0], a[1], a[2]);
    let vel = a.get(3).copied().unwrap_or(80.0);
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        return;
    };
    let voicing = PianoVoicing::from_params(&hp);
    println!("note | dB @0.5 1 2 3 4 6 8 | T20 s");
    for &note in &[28u8, 36, 48, 60, 67, 72, 79, 84, 91, 96] {
        let mut p = NoteParams::new(note, vel / 127.0, &voicing, SR);
        p.t60_f0 *= ts;
        p.prompt_ratio *= ps;
        for d in &mut p.detune_cents {
            *d *= ds;
        }
        let mut n = PianoNote::new(p, SR);
        let out: Vec<f32> = (0..(9.0 * SR) as usize).map(|_| n.tick(1.0)).collect();
        let w = (0.05 * SR) as usize;
        let lvl = |t: f32| {
            let s = (t * SR) as usize;
            rms_db(&out[s..s + w])
        };
        let r = lvl(0.0).max(lvl(0.05));
        let mut t20 = 9.0;
        let mut t = 0.05;
        while t < 8.9 {
            if lvl(t) < r - 20.0 {
                t20 = t;
                break;
            }
            t += 0.05;
        }
        let s: String = [0.5f32, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0]
            .iter()
            .map(|&t| format!("{:>6.1}", lvl(t) - r))
            .collect();
        println!("{note:>4} |{s} | {t20:.2}");
    }
}
