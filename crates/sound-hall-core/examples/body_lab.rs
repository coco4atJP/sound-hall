//! Renders short phrases on the acoustic string instruments (guitar, violin family, harp,
//! koto, ...) for listening tests of their radiating bodies.
//!
//! ```text
//! cargo run --release -p sound-hall-core --example body_lab -- <out_dir> [program ...]
//! ```

use std::fs::File;
use std::io::BufWriter;

use sound_hall_core::{get_preset, write_wav_i16, SoundHallEngine};

const SR: f32 = 44100.0;

type Ev = (f32, u8, u8, u8);

fn render_events(program: u8, events: &[Ev], secs: f32) -> Vec<f32> {
    let mut engine = SoundHallEngine::new(SR);
    engine.program_change(0, program);
    let mut evs = events.to_vec();
    evs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total = (secs * SR) as usize;
    let mut out = vec![0.0_f32; total * 2];
    let (mut pos, mut ei) = (0usize, 0usize);
    while pos < total {
        while ei < evs.len() && (evs[ei].0 * SR) as usize <= pos {
            let (_, kind, a, b) = evs[ei];
            match kind {
                0 => engine.note_on(0, a, b),
                _ => engine.note_off(0, a),
            }
            ei += 1;
        }
        let next = evs
            .get(ei)
            .map_or(total, |e| ((e.0 * SR) as usize).clamp(pos + 1, total));
        let n = (next - pos).min(256);
        engine.render_stereo(&mut out[pos * 2..(pos + n) * 2]);
        pos += n;
    }
    out
}

/// A slow melody, then a broken chord left ringing, around the instrument's own range.
fn phrase(program: u8) -> (Vec<Ev>, f32) {
    let (lo, hi) = get_preset(program).pitch_range;
    let root =
        (((lo as u16 + hi as u16) / 2) as u8).clamp(lo.saturating_add(7), hi.saturating_sub(12));
    let mut ev = Vec::new();
    let mut t = 0.2;
    for (step, len, vel) in [
        (0i8, 0.6, 80u8),
        (2, 0.6, 76),
        (4, 0.6, 84),
        (7, 1.2, 96),
        (5, 0.6, 78),
        (4, 0.6, 72),
        (2, 0.6, 70),
        (0, 1.6, 82),
    ] {
        let n = (root as i8 + step) as u8;
        ev.push((t, 0, n, vel));
        ev.push((t + len * 0.95, 1, n, 0));
        t += len;
    }
    t += 0.4;
    for (k, step) in [-12i8, -5, 0, 4, 7].into_iter().enumerate() {
        let n = (root as i8 + step).max(lo as i8) as u8;
        ev.push((t + k as f32 * 0.09, 0, n, 88));
        ev.push((t + 2.4, 1, n, 0));
    }
    (ev, t + 4.0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.first().map_or(".", |s| s.as_str());
    let programs: Vec<u8> = if args.len() > 1 {
        args[1..].iter().filter_map(|a| a.parse().ok()).collect()
    } else {
        vec![24, 25, 40, 42, 46, 107]
    };
    for program in programs {
        let (ev, secs) = phrase(program);
        let st = render_events(program, &ev, secs);
        let path = format!(
            "{dir}/{program:03}_{}.wav",
            get_preset(program)
                .name_en
                .replace([' ', '/', '(', ')'], "_")
        );
        let mut w = BufWriter::new(File::create(&path).expect("create wav"));
        write_wav_i16(&mut w, SR as u32, 2, &st, false).expect("write wav");
        println!("wrote {path}");
    }
}
