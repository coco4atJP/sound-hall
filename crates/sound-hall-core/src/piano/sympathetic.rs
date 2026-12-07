//! Sympathetic strings: every undamped string of the piano picks up the bridge motion and
//! rings at its own pitch. With the sustain pedal down all 88 strings are free; with it up
//! only the top strings (which have no dampers) are.

use super::params::{aftersound_t60, stretch_cents};
use crate::dsp::math::flush_denormal;

const FIRST_KEY: u8 = 21;
const KEYS: usize = 88;
/// Decay of a damped string (s).
const DAMPED_T60: f32 = 0.08;

struct SymString {
    buf: Vec<f32>,
    mask: usize,
    pos: usize,
    delay: f32,
    g_open: f32,
    g_damped: f32,
    prev: f32,
    energy: f32,
    gain_l: f32,
    gain_r: f32,
    undamped: bool,
}

pub struct SympatheticStrings {
    strings: Vec<SymString>,
    energy_decay: f32,
}

impl SympatheticStrings {
    pub fn new(sr: f32) -> Self {
        let sr = if sr.is_finite() {
            sr.max(8000.0)
        } else {
            44100.0
        };
        let strings = (0..KEYS)
            .map(|i| {
                let note = FIRST_KEY + i as u8;
                let kb = note as f32;
                let f0 = 440.0 * 2.0_f32.powf((kb - 69.0 + stretch_cents(kb) / 100.0) / 12.0);
                let period = sr / f0;
                let loop_gain = |t60: f32| 10.0_f32.powf(-3.0 * period / (sr * t60));
                let pos = ((kb - 64.5) / 43.5).clamp(-1.0, 1.0) * 0.5;
                let buf_len = (period.ceil() as usize + 4).next_power_of_two();
                SymString {
                    buf: vec![0.0; buf_len],
                    mask: buf_len - 1,
                    pos: 0,
                    delay: (period - 0.5).max(1.0),
                    g_open: loop_gain(aftersound_t60(kb) * 0.6),
                    g_damped: loop_gain(DAMPED_T60),
                    prev: 0.0,
                    energy: 0.0,
                    gain_l: 1.0 - pos,
                    gain_r: 1.0 + pos,
                    undamped: note > 88,
                }
            })
            .collect();
        Self {
            strings,
            energy_decay: (-1.0 / (0.05 * sr)).exp(),
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.strings {
            s.buf.fill(0.0);
            s.prev = 0.0;
            s.energy = 0.0;
        }
    }

    /// Sets whether the string of MIDI key `note` is free to vibrate.
    pub fn set_undamped(&mut self, note: u8, undamped: bool) {
        if let Some(s) = note
            .checked_sub(FIRST_KEY)
            .and_then(|i| self.strings.get_mut(i as usize))
        {
            s.undamped = undamped;
        }
    }

    /// Bridge motion in, summed string forces (stereo by key position) out.
    #[inline]
    pub fn process(&mut self, input: f32) -> (f32, f32) {
        let mut out_l = 0.0;
        let mut out_r = 0.0;
        let ed = self.energy_decay;
        for s in &mut self.strings {
            if !s.undamped && s.energy < 1e-14 {
                continue;
            }
            let mask = s.mask;
            let d = s.delay;
            let di = d as usize;
            let frac = d - di as f32;
            let i0 = s.pos.wrapping_sub(di) & mask;
            let i1 = i0.wrapping_sub(1) & mask;
            let read = s.buf[i0] * (1.0 - frac) + s.buf[i1] * frac;
            let y = 0.5 * (read + s.prev);
            s.prev = flush_denormal(read);
            let g = if s.undamped { s.g_open } else { s.g_damped };
            let x = if s.undamped { input } else { 0.0 };
            s.buf[s.pos] = flush_denormal(y * g + x);
            s.pos = s.pos.wrapping_add(1) & mask;
            s.energy = flush_denormal(s.energy * ed + y * y * (1.0 - ed));
            out_l += y * s.gain_l;
            out_r += y * s.gain_r;
        }
        (out_l, out_r)
    }
}
