use std::f32::consts::{LN_2, PI, TAU};

use super::envelope::HumanVibrato;
use super::filter::{
    Allpass1, BodyResonator, DcBlocker, FormantBank, FormantPreset, InstrumentBody, OnePoleLp,
};
use super::math::{flush_denormal, soft_limit, wrap_phase, Rng};
use super::oscillator::{poly_blep, PolyBlepOsc, Waveform};

/// Fractional delay line using 4-point Catmull-Rom / Hermite cubic interpolation.
#[derive(Clone, Debug)]
pub struct DelayLine {
    buf: Vec<f32>,
    write_idx: usize,
    mask: usize,
}

impl DelayLine {
    pub fn new(max_delay_samples: usize) -> Self {
        let size = (max_delay_samples.max(16) + 16).next_power_of_two();
        Self {
            buf: vec![0.0; size],
            write_idx: 0,
            mask: size - 1,
        }
    }

    pub fn clear(&mut self) {
        self.buf.fill(0.0);
        self.write_idx = 0;
    }

    #[inline]
    pub fn max_delay(&self) -> usize {
        self.buf.len().saturating_sub(4)
    }

    #[inline]
    pub fn write(&mut self, sample: f32) {
        self.buf[self.write_idx] = flush_denormal(sample);
        self.write_idx = (self.write_idx + 1) & self.mask;
    }

    /// Reads at integer delay `delay_samples >= 1`.
    #[inline]
    pub fn read_int(&self, delay_samples: usize) -> f32 {
        let d = delay_samples.clamp(1, self.max_delay());
        self.buf[self.write_idx.wrapping_sub(d) & self.mask]
    }

    /// Reads at fractional delay `delay_samples >= 2.0` with 4-point Hermite cubic interpolation.
    #[inline]
    pub fn read_frac(&self, delay_samples: f32) -> f32 {
        let max_d = (self.max_delay() as f32).max(2.0);
        let delay = if delay_samples.is_finite() {
            delay_samples.clamp(2.0, max_d)
        } else {
            2.0
        };
        let idx_f = delay.floor();
        let t = delay - idx_f;
        let d = (idx_f as usize).max(2);

        let ym1 = self.buf[self.write_idx.wrapping_sub(d.saturating_sub(1)) & self.mask];
        let y0 = self.buf[self.write_idx.wrapping_sub(d) & self.mask];
        let y1 = self.buf[self.write_idx.wrapping_sub(d + 1) & self.mask];
        let y2 = self.buf[self.write_idx.wrapping_sub(d + 2) & self.mask];

        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
        ((c3 * t + c2) * t + c1) * t + c0
    }
}

/// Extended Karplus-Strong plucked string waveguide with pick-comb, stiffness dispersion,
/// optional buzz nonlinearity (Sitar/Shamisen), and wooden body resonance.
///
/// The loop honours the requested RT60 exactly (no hidden per-period loss and no `tanh`
/// compression inside the feedback path), and the excitation is DC-free so the energy of the
/// pluck goes into the musical partials instead of a slowly decaying DC offset.
#[derive(Clone, Debug)]
pub struct PluckedStringModel {
    delay: DelayLine,
    pick_comb_buf: Vec<f32>,
    pick_comb_idx: usize,
    prev_loop: f32,
    dispersion: [Allpass1; MAX_DISPERSION_SECTIONS],
    ap_sections: usize,
    ap_coeff: f32,
    buzz_dc: DcBlocker,
    out_dc: DcBlocker,
    exc_lp: OnePoleLp,
    exc_hp: OnePoleLp,
    exc_pole_start: f32,
    exc_pole_end: f32,
    exc_hp_pole: f32,
    exc_mod: f32,
    exc_mod_coeff: f32,
    contact_total: usize,
    contact_remaining: usize,
    body: BodyResonator,
    rng: Rng,
    exc_remaining: usize,
    exc_total: usize,
    // Continue processing the excitation filters after the finger has left.
    filter_tail: usize,
    edge_samples: f32,
    damper_gain: f32,
    damper_k: f32,
    // Per-string individuality derived from the voice seed.
    detune_ratio: f32,
    damping_scale: f32,
    // Lightly coupled detuned sympathetic resonance (beating / sustain wobble).
    sym_re: f32,
    sym_im: f32,
    sym_rot_re: f32,
    sym_rot_im: f32,
    sym_drive: f32,
    sym_coupling: f32,
    sym_detune_ratio: f32,
    sym_rt60_scale: f32,
    hardness: f32,
    pick_pos: f32,
    brightness: f32,
    rt60: f32,
    release_damping: f32,
    buzz: f32,
    velocity: f32,
    released: bool,
    // Loop coefficients cached per (frequency, damper state); recomputed only on change.
    cached_freq: f32,
    cached_released: bool,
    loop_b: f32,
    loop_use_ap: bool,
    loop_delay: f32,
    loop_rho: f32,
}

/// Maximum number of cascaded first-order allpass sections used for string dispersion.
pub const MAX_DISPERSION_SECTIONS: usize = 4;

/// Phase delay (samples) of the first-order allpass `(a + z^-1) / (1 + a z^-1)` at `w` rad.
#[inline]
fn allpass_phase_delay(a: f32, w: f32) -> f32 {
    if w > 1e-4 {
        1.0 - 2.0 * (a * w.sin()).atan2(1.0 + a * w.cos()) / w
    } else {
        (1.0 - a) / (1.0 + a)
    }
}

/// Phase delay (samples) of the 2-point loop FIR `(1 - b) + b z^-1` at `w` rad.
#[inline]
fn fir_phase_delay(b: f32, w: f32) -> f32 {
    if w > 1e-4 {
        (b * w.sin()).atan2((1.0 - b) + b * w.cos()) / w
    } else {
        b
    }
}

/// Designs the allpass coefficient that makes a string loop reproduce stiff-string
/// inharmonicity `f_n = n f0 sqrt(1 + B n^2) / sqrt(1 + B)` (partial 1 stays in tune).
///
/// Golden-section least-squares fit of the loop's frequency-dependent delay to the target
/// partial delays (weighted toward the perceptually dominant low partials, up to ~5 kHz).
pub fn design_dispersion(f0: f32, sr: f32, fir_b: f32, inharm_b: f32, sections: usize) -> f32 {
    let sections = sections.clamp(1, MAX_DISPERSION_SECTIONS) as f32;
    let f_max = (0.4 * sr).min(5000.0);
    let norm = (1.0 + inharm_b).sqrt();
    let partial = |n: f32| n * f0 * (1.0 + inharm_b * n * n).sqrt() / norm;
    let mut k_max = 1;
    while k_max < 16 && partial((k_max + 1) as f32) < f_max {
        k_max += 1;
    }
    if k_max < 2 || inharm_b <= 0.0 {
        return 0.0;
    }
    let w = |n: f32| TAU * partial(n) / sr;
    let target = |n: f32| n * sr / partial(n);
    let model =
        |a: f32, n: f32| fir_phase_delay(fir_b, w(n)) + sections * allpass_phase_delay(a, w(n));
    let error = |a: f32| {
        let (m1, t1) = (model(a, 1.0), target(1.0));
        let mut e = 0.0_f32;
        for k in 2..=k_max {
            let n = k as f32;
            let d = (model(a, n) - m1) - (target(n) - t1);
            e += d * d / n;
        }
        e
    };
    // Golden-section search over a in [-0.94, 0]
    let (mut lo, mut hi) = (-0.94_f32, 0.0_f32);
    let g = 0.618_034_f32;
    let mut x1 = hi - g * (hi - lo);
    let mut x2 = lo + g * (hi - lo);
    let (mut e1, mut e2) = (error(x1), error(x2));
    for _ in 0..28 {
        if e1 < e2 {
            hi = x2;
            x2 = x1;
            e2 = e1;
            x1 = hi - g * (hi - lo);
            e1 = error(x1);
        } else {
            lo = x1;
            x1 = x2;
            e1 = e2;
            x2 = lo + g * (hi - lo);
            e2 = error(x2);
        }
    }
    0.5 * (lo + hi)
}

impl PluckedStringModel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        freq: f32,
        sr: f32,
        velocity: f32,
        pick_pos: f32,
        brightness: f32,
        rt60: f32,
        release_damping: f32,
        stiffness: f32,
        buzz: f32,
        body_specs: [(f32, f32, f32); 3],
        body_dry: f32,
        body_wet: f32,
        seed: u64,
    ) -> Self {
        let sr = sr.max(8000.0);
        let freq = freq.clamp(16.0, 0.42 * sr);
        let max_delay = ((sr / 15.0) as usize).max(512);
        let period = (sr / freq).clamp(4.0, max_delay as f32);
        // Excite for exactly one string period so the loop is filled with one clean cycle
        let exc_total = period.round().clamp(4.0, max_delay as f32 - 4.0) as usize;
        let pick_comb_len = (exc_total + 16).next_power_of_two();
        let brightness = brightness.clamp(0.05, 0.99);
        let velocity = velocity.clamp(0.05, 1.0);
        // Pluck/hammer hardness: harder (and brighter) attacks put more energy in the upper
        // partials — the main timbral cue of playing dynamics on any struck/plucked string.
        let hardness = (brightness * (0.35 + 0.65 * velocity)).clamp(0.05, 1.0);
        let exc_fc = 600.0 + hardness * hardness.sqrt() * 11000.0;

        // Everything below is deterministic for a given voice seed, while differing from
        // string to string / note to note: tuning, damping, beating, contact time and the
        // friction fluctuations during the attack.
        let mut rng = Rng::new(seed);
        let detune_cents = rng.next_f32_bipolar() * 2.8;
        let detune_ratio = 2.0_f32.powf(detune_cents / 1200.0);
        let damping_scale = 0.90 + 0.22 * rng.next_f32_unipolar();

        let beat_hz = 0.35 + 1.35 * rng.next_f32_unipolar();
        // Convert the fractional separation to a frequency ratio before taking the log.
        let beat_cents = ((beat_hz / freq.max(16.0)).ln_1p() / LN_2 * 1200.0).clamp(1.5, 12.0);
        let beat_ratio = 2.0_f32.powf(beat_cents / 1200.0);
        let sym_detune_ratio = if rng.next_f32_unipolar() < 0.5 {
            1.0 / beat_ratio
        } else {
            beat_ratio
        };
        let sym_coupling = 0.10 + 0.12 * rng.next_f32_unipolar();
        let sym_rt60_scale = 1.05 + 0.45 * rng.next_f32_unipolar();

        // Finger/pick contact length: soft fingers stay on the string longer than a hard
        // pick; jittered per voice and stretched to at least the initial excitation period.
        let contact_ms =
            (2.0 + 6.0 * (1.0 - hardness) + 2.0 * rng.next_f32_bipolar()).clamp(1.0, 10.0);
        let contact_samples = ((contact_ms * 0.001 * sr).round() as usize).max(32);
        let contact_total = contact_samples.max(exc_total);
        // Contact starts brighter and relaxes as the finger/nail/pick leaves the string.
        let fc_start = exc_fc * (1.05 + 0.25 * rng.next_f32_unipolar());
        let fc_end = exc_fc * (0.52 + 0.18 * rng.next_f32_unipolar());
        let mod_hz = 160.0 + 360.0 * rng.next_f32_unipolar();
        let exc_mod_coeff = 1.0 - (-TAU * mod_hz / sr).exp();
        let exc_mod = rng.next_f32_bipolar() * 0.5;

        Self {
            delay: DelayLine::new(max_delay),
            pick_comb_buf: vec![0.0; pick_comb_len],
            pick_comb_idx: 0,
            prev_loop: 0.0,
            dispersion: core::array::from_fn(|_| Allpass1::new()),
            // Default: one gentle section for steel-string stiffness
            ap_sections: if stiffness > 0.02 { 1 } else { 0 },
            ap_coeff: -0.32 * stiffness.clamp(0.0, 0.95),
            // In-loop DC blocker: corner far below any string pitch so it adds no damping
            buzz_dc: DcBlocker::with_cutoff(4.0, sr),
            out_dc: DcBlocker::with_cutoff(12.0, sr),
            exc_lp: OnePoleLp::new(),
            exc_hp: OnePoleLp::new(),
            exc_pole_start: OnePoleLp::coeff_from_cutoff(fc_start, sr),
            exc_pole_end: OnePoleLp::coeff_from_cutoff(fc_end, sr),
            exc_hp_pole: OnePoleLp::coeff_from_cutoff(freq * 0.5, sr),
            exc_mod,
            exc_mod_coeff,
            contact_total,
            contact_remaining: contact_total,
            body: BodyResonator::new(body_specs, body_dry, body_wet, sr),
            rng,
            exc_remaining: exc_total,
            exc_total,
            filter_tail: 4 * exc_total,
            edge_samples: (0.10 * period)
                .min(sr * (0.0014 - 0.001 * hardness))
                .max(1.0),
            damper_gain: 1.0,
            damper_k: 1.0 - (-1.0 / (0.002 * sr)).exp(),
            detune_ratio,
            damping_scale,
            sym_re: 0.0,
            sym_im: 0.0,
            sym_rot_re: 1.0,
            sym_rot_im: 0.0,
            sym_drive: 0.0,
            sym_coupling,
            sym_detune_ratio,
            sym_rt60_scale,
            hardness,
            pick_pos: pick_pos.clamp(0.04, 0.5),
            brightness,
            rt60: rt60.max(0.05),
            release_damping: release_damping.clamp(0.01, 10.0),
            buzz: buzz.clamp(0.0, 1.0),
            velocity,
            released: false,
            cached_freq: -1.0,
            cached_released: false,
            loop_b: 0.0,
            loop_use_ap: false,
            loop_delay: period,
            loop_rho: 0.99,
        }
    }

    pub fn release(&mut self) {
        self.released = true;
    }

    /// Makes the string stiff like a real piano string: designs `sections` cascaded allpasses
    /// so partials follow `f_n = n f0 sqrt(1 + B n^2)` for inharmonicity coefficient `inharm_b`.
    /// Returns the designed allpass coefficient (reusable for unison strings via
    /// [`Self::set_dispersion`]).
    pub fn set_inharmonicity(&mut self, freq: f32, sr: f32, inharm_b: f32, sections: usize) -> f32 {
        let sr = sr.max(8000.0);
        let freq = freq.clamp(16.0, 0.42 * sr);
        let b = self.loop_fir_b(sr / freq);
        let a = design_dispersion(freq, sr, b, inharm_b.clamp(0.0, 0.05), sections);
        self.set_dispersion(sections, a);
        a
    }

    /// Sets the dispersion allpass cascade directly (`sections` × coefficient `a`).
    pub fn set_dispersion(&mut self, sections: usize, a: f32) {
        self.ap_sections = sections.min(MAX_DISPERSION_SECTIONS);
        self.ap_coeff = a.clamp(-0.94, 0.0);
        self.cached_freq = -1.0;
    }

    /// Loop filter damping parameter `b` (0 = bright, 0.46 = warm).
    fn loop_fir_b(&self, period: f32) -> f32 {
        let eff_bright = (self.brightness * (0.65 + 0.35 * self.velocity)).clamp(0.05, 0.98);
        let mut b = (1.0 - eff_bright) * 0.46;
        if period < 12.0 {
            b *= (period / 12.0).clamp(0.1, 1.0);
        }
        b
    }

    /// Recomputes loop filter, dispersion, fractional delay and loss for `freq`.
    fn update_loop(&mut self, freq: f32, sr: f32) {
        self.cached_freq = freq;
        self.cached_released = self.released;
        let period = sr / freq;
        let w = TAU * freq / sr;

        let b = self.loop_fir_b(period);
        let d_fir = fir_phase_delay(b, w);

        // Dispersion allpass cascade (string stiffness)
        let use_ap = self.ap_sections > 0 && self.ap_coeff < -1e-4 && period > 10.0;
        let d_ap = if use_ap {
            self.ap_sections as f32 * allpass_phase_delay(self.ap_coeff, w)
        } else {
            0.0
        };

        // RT60 loss per period (bass rings longer, treble decays faster); the damper
        // (note-off) shortens it to `release_damping`. Per-string damping is seeded at
        // construction so individual strings differ slightly in sustain.
        let pitch_scale = (261.63 / freq.max(40.0)).powf(0.32).clamp(0.45, 2.2);
        let target_rt60 = if self.released {
            self.rt60.min(self.release_damping)
        } else {
            self.rt60 * pitch_scale * self.damping_scale
        };

        self.loop_b = b;
        self.loop_use_ap = use_ap;
        self.loop_delay = (period - d_fir - d_ap).max(2.0);
        self.loop_rho = 0.001_f32
            .powf(1.0 / (target_rt60.max(0.015) * freq))
            .clamp(0.65, 0.99985);

        // Lightly coupled detuned secondary resonance (dual polarization / sympathetic
        // string). Its drive is normalised by (1 - decay) so the steady-state coupling stays
        // at `sym_coupling` regardless of pitch or RT60, and |rot| < 1 keeps it stable.
        let sym_freq = (freq * self.sym_detune_ratio).clamp(16.0, 0.42 * sr);
        let sym_rt60 = if self.released {
            (self.rt60.min(self.release_damping) * 0.65).max(0.015)
        } else {
            (self.rt60 * self.damping_scale * self.sym_rt60_scale).max(0.02)
        };
        let sym_decay = (-(6.907755 / sym_rt60) / sr).exp();
        let sym_w = TAU * sym_freq / sr;
        self.sym_rot_re = sym_decay * sym_w.cos();
        self.sym_rot_im = sym_decay * sym_w.sin();
        self.sym_drive = self.sym_coupling * (1.0 - sym_decay);
    }

    #[inline]
    pub fn next_sample(&mut self, freq: f32, sr: f32) -> f32 {
        let sr = sr.max(8000.0);
        let freq = (freq.clamp(16.0, 0.42 * sr) * self.detune_ratio).clamp(16.0, 0.42 * sr);
        if (freq - self.cached_freq).abs() > 1e-3 || self.released != self.cached_released {
            self.update_loop(freq, sr);
        }

        // Excitation: one period of the string's initial state, blending
        //  - displacement: triangle with apex at the pick point (partials ~ sin(n*pi*b)/n^2,
        //    soft finger / felt character), and
        //  - velocity: zero-mean pulse of duty b (partials ~ sin(n*pi*b)/n, pick / hard
        //    hammer character),
        // by attack hardness, plus a pick-point-combed noise burst for grit. Everything is
        // hardness low-passed and DC-free; pick-position notches come out naturally.
        // During and just after the initial period the contact evolves: the pickup/finger
        // noise fluctuates, the effective pick point and hardness wobble slightly, the
        // contact low-pass darkens as the finger/pick releases, and a decaying friction
        // tail continues for the seeded contact time (a few ms).
        let mut exc = 0.0_f32;
        if self.exc_remaining > 0 || self.contact_remaining > 0 {
            let shape_active = self.exc_remaining > 0;
            let contact_prog = if self.contact_total > 0 {
                (1.0 - self.contact_remaining as f32 / self.contact_total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            // Smoothed random friction fluctuation over the attack (seeded by the voice RNG).
            let wobble = self.rng.next_f32_bipolar();
            self.exc_mod += self.exc_mod_coeff * (wobble - self.exc_mod);
            let friction = (0.86 + 0.22 * self.exc_mod).clamp(0.55, 1.2);
            let beta = (self.pick_pos + 0.007 * self.exc_mod).clamp(0.04, 0.5);

            let noise = self.rng.next_f32_bipolar() * 0.55 + self.rng.next_pink() * 0.38;
            let mask = self.pick_comb_buf.len() - 1;
            let pick_d = ((sr / freq * beta).round() as usize).clamp(1, mask);
            self.pick_comb_buf[self.pick_comb_idx] = noise;
            let delayed_pick = self.pick_comb_buf[self.pick_comb_idx.wrapping_sub(pick_d) & mask];
            self.pick_comb_idx = (self.pick_comb_idx + 1) & mask;
            let combed_noise = (noise - delayed_pick) * 0.5;

            let grit = 0.12 + 0.28 * self.brightness * self.velocity;
            let mut raw = 0.0_f32;
            if shape_active {
                let prog = 1.0 - (self.exc_remaining as f32 / self.exc_total as f32);
                // Put the narrow, strong part of the pulse halfway through the
                // excitation. The splice then crosses the low-force side of
                // the string, even for a hard pick close to the bridge.
                let x = wrap_phase(prog + 0.5 + beta * 0.5);
                let tri = if x < beta {
                    x / beta
                } else {
                    (1.0 - x) / (1.0 - beta)
                };
                // A real finger has finite contact width. Round both edges
                // of the velocity pulse, keeping its area and pick notches.
                let width = (0.22 * beta).min(self.edge_samples / self.exc_total as f32);
                let dist = ((prog - 0.5).abs() - beta * 0.5) / width;
                let u = (0.5 - 0.5 * dist).clamp(0.0, 1.0);
                let pulse = u * u * (3.0 - 2.0 * u) - beta;
                let h = (self.hardness + 0.035 * self.exc_mod).clamp(0.05, 1.0);
                let shape = (2.0 * tri - 1.0) * (1.0 - h) + pulse * 2.4 * h;
                // The force at either end of the one-period buffer is
                // generally nonzero even where displacement crosses zero.
                // Splice in the friction-only tail without a step.
                let n = self.exc_remaining.min(self.exc_total - self.exc_remaining);
                let u = (n as f32 / self.edge_samples).min(1.0);
                let window = u * u * (3.0 - 2.0 * u);
                let tail = 0.75 * (1.0 - contact_prog).powi(2);
                let noise_window = if prog < 0.5 {
                    window
                } else {
                    window + (1.0 - window) * tail
                };
                raw +=
                    shape * window * (1.0 - grit) + combed_noise * grit * friction * noise_window;
            } else {
                // Friction tail after the initial one-period state has filled the loop.
                let tail = (1.0 - contact_prog).max(0.0);
                raw += combed_noise * grit * friction * tail * tail * 0.75;
            }

            let pole = (self.exc_pole_start
                + (self.exc_pole_end - self.exc_pole_start) * contact_prog
                + 0.025 * self.exc_mod)
                .clamp(0.0, 0.9999);
            let lp = self.exc_lp.process_pole(raw, pole);
            let shaped = lp - self.exc_hp.process_pole(lp, self.exc_hp_pole);
            exc = shaped * self.velocity * 0.55;
            if self.exc_remaining > 0 {
                self.exc_remaining -= 1;
            }
            if self.contact_remaining > 0 {
                self.contact_remaining -= 1;
            }
        } else if self.filter_tail > 0 {
            // Cutting the high-pass state here used to inject a broadband
            // impulse, then recirculate it on every period of a bass note.
            let lp = self.exc_lp.process_pole(0.0, self.exc_pole_end);
            exc = (lp - self.exc_hp.process_pole(lp, self.exc_hp_pole)) * self.velocity * 0.55;
            self.filter_tail -= 1;
        }

        let delayed = self.delay.read_frac(self.loop_delay);

        // 2-point FIR lowpass
        let b = self.loop_b;
        let lp = (1.0 - b) * delayed + b * self.prev_loop;
        self.prev_loop = delayed;

        // Dispersion allpass cascade
        let mut filtered = lp;
        if self.loop_use_ap {
            let a = self.ap_coeff;
            for ap in &mut self.dispersion[..self.ap_sections] {
                filtered = ap.process(filtered, a);
            }
        }

        // Optional buzz bridge (Sitar jawari / Shamisen sawari): the string grazes a curved
        // bridge on one side. Modelled as a *passive* one-sided soft contact (|y| <= |x|), so
        // it spreads energy into bright buzzing partials without ever adding energy — the
        // string still decays naturally and the buzz grows with playing strength.
        if self.buzz > 0.01 {
            let t = 0.10 * (1.0 - 0.6 * self.buzz);
            if filtered < -t {
                filtered = -t + (filtered + t) * (1.0 - 0.5 * self.buzz);
            }
            filtered = self.buzz_dc.process(filtered);
        }

        if self.released {
            // Move the damper onto the string over several ms, preserving
            // continuity even if a note-off occurs at a waveform peak.
            self.damper_gain += (self.loop_rho - self.damper_gain) * self.damper_k;
        } else {
            self.damper_gain = self.loop_rho;
        }
        let loop_val = soft_limit(filtered * self.damper_gain + exc);
        self.delay.write(loop_val);

        // Feed-forward sympathetic resonance: a lightly coupled, slightly detuned mode
        // driven by the string. Mixing it back produces slow beating / sustain wobble and
        // cannot destabilise the waveguide loop because nothing is fed back into it.
        let re = self.sym_re;
        let im = self.sym_im;
        let drive = loop_val * self.sym_drive;
        self.sym_re = flush_denormal(re * self.sym_rot_re - im * self.sym_rot_im + drive);
        self.sym_im = flush_denormal(re * self.sym_rot_im + im * self.sym_rot_re);
        let radiated = soft_limit(loop_val + self.sym_re);

        self.out_dc.process(self.body.process(radiated))
    }
}

/// Violin body template: `(frequency Hz, Q, gain dB)` of the main radiating features —
/// A0 air (Helmholtz) mode, CBR, the strong B1-/B1+ corpus modes, the ~1.2 kHz dip and the
/// 2-3 kHz "bridge hill". Lower-family instruments scale it by their `body_scale`.
const VIOLIN_BODY: [(f32, f32, f32); 8] = [
    (275.0, 9.0, 6.0),
    (405.0, 7.0, 2.0),
    (465.0, 11.0, 6.0),
    (545.0, 9.0, 6.0),
    (720.0, 6.0, 2.0),
    (1250.0, 1.8, -1.5),
    (2700.0, 0.9, 12.0),
    (3700.0, 3.0, 3.0),
];

/// Builds a violin-family body: modes up to ~1 kHz scale with body size, the bridge hill and
/// the radiation roll-off scale more gently (bridge and string mass scale less than the box).
fn violin_family_body(scale: f32, section: bool, sr: f32) -> InstrumentBody {
    let s = scale.clamp(0.15, 1.5);
    let mut peaks = [(0.0_f32, 1.0_f32, 0.0_f32); 8];
    for (dst, &(f, q, g)) in peaks.iter_mut().zip(VIOLIN_BODY.iter()) {
        let fs = if f < 1000.0 { f * s } else { f * s.sqrt() };
        // A section averages over different bridge resonances. Keep the
        // lower body modes, but avoid stacking identical treble peaks.
        *dst = if section {
            (fs, q * 0.55, g * if f > 2000.0 { 0.52 } else { 0.7 })
        } else {
            (fs, q, g)
        };
    }
    InstrumentBody::new(230.0 * s, 5500.0 * s.powf(0.4), &peaks, sr)
}

/// One player of a bowed-string voice: band-limited Helmholtz sawtooth with its own tuning,
/// human vibrato, bow-change timing and stage position.
#[derive(Clone, Debug)]
struct BowPlayer {
    osc: PolyBlepOsc,
    corner_lp: OnePoleLp,
    corner_lp2: OnePoleLp,
    vibrato: HumanVibrato,
    rosin_lp: OnePoleLp,
    noise: Rng,
    pressure: f32,
    stroke_phase: f32,
    stroke_step: f32,
    detune: f32,
    onset_samples: f32,
    elapsed_samples: f32,
    gain_l: f32,
    gain_r: f32,
}

/// Bowed string: Helmholtz stick-slip motion makes the bridge force a sawtooth whose corners
/// round off with lighter bowing. A band-limited sawtooth (bow force/speed controlling the
/// corner rounding, slip-synchronous rosin noise) drives a resonant string loop (solo) and a
/// measured violin-family body (A0/B1 modes, bridge hill) — or, for ensembles, a section of
/// four independently tuned, vibrato'd and timed players spread across the stage.
#[derive(Clone, Debug)]
pub struct BowedStringModel {
    delay: DelayLine,
    prev_loop: f32,
    players: Vec<BowPlayer>,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    body_l: InstrumentBody,
    body_r: Option<InstrumentBody>,
    bow_pressure: f32,
    tilt_hz: f32,
    rosin_noise: f32,
}

impl BowedStringModel {
    /// Compensates the body's resonance gain (bridge hill ~ +12 dB) so the raw output stays
    /// well inside the voice's linear range.
    const BODY_TRIM: f32 = 0.22;

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sr: f32,
        bow_pressure: f32,
        brightness: f32,
        rosin_noise: f32,
        ensemble_detune: f32,
        body_scale: f32,
        vibrato_rate: f32,
        seed: u64,
    ) -> Self {
        let sr = sr.max(8000.0);
        let max_delay = ((sr / 15.0) as usize).max(512);
        let mut rng = Rng::new(seed);
        let section = ensemble_detune > 0.0005;
        let ensemble_detune = ensemble_detune.clamp(0.0, 0.05);

        // (detune, onset ms, pan) per desk; random jitter keeps every note different
        const DESKS: [(f32, f32, f32); 4] = [
            (0.0, 0.0, -0.35),
            (0.7, 9.0, 0.30),
            (-0.9, 17.0, -0.10),
            (0.4, 26.0, 0.45),
        ];
        let count = if section { 4 } else { 1 };
        let mut players = Vec::with_capacity(count);
        for (i, &(det, onset_ms, pan)) in DESKS.iter().enumerate().take(count) {
            let jitter = 0.7 + 0.6 * rng.next_f32_unipolar();
            let detune = if section {
                1.0 + det * ensemble_detune * jitter
            } else {
                1.0
            };
            let onset = if section {
                (onset_ms + 5.0 * rng.next_f32_bipolar()).max(0.0) * 0.001 * sr
            } else {
                0.0
            };
            let pan = if section { pan } else { 0.0 };
            let vib_rate = vibrato_rate * (0.93 + 0.14 * rng.next_f32_unipolar());
            let vib_delay = 0.16 + 0.18 * rng.next_f32_unipolar();
            let mut noise = Rng::new(seed ^ (i as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03));
            players.push(BowPlayer {
                osc: PolyBlepOsc::new(seed ^ ((i as u64 + 1) * 0x2545_F491))
                    .with_phase(if i == 0 { 0.0 } else { rng.next_f32_unipolar() }),
                corner_lp: OnePoleLp::new(),
                corner_lp2: OnePoleLp::new(),
                // The first random draw sets vibrato phase. Seeds that
                // differ only in the low bits give identical first draws.
                vibrato: HumanVibrato::new(vib_rate, vib_delay, 0.35, noise.next_u64()),
                rosin_lp: OnePoleLp::new(),
                pressure: 1.0 + 0.13 * noise.next_f32_bipolar(),
                // Independent bow reversals on long notes. Start away from
                // a reversal, so a short note gets only its written attack.
                stroke_phase: 0.08 + 0.45 * noise.next_f32_unipolar(),
                stroke_step: 1.0 / (sr * (2.4 + 1.5 * noise.next_f32_unipolar())),
                noise,
                detune,
                onset_samples: onset,
                elapsed_samples: 0.0,
                gain_l: 1.0 - pan * 0.6,
                gain_r: 1.0 + pan * 0.6,
            });
        }

        // Keep section unisons centered even as individual tuning varies.
        let center = players.iter().map(|p| p.detune).sum::<f32>() / count as f32;
        for p in &mut players {
            p.detune /= center;
        }

        Self {
            delay: DelayLine::new(if section { 16 } else { max_delay }),
            prev_loop: 0.0,
            players,
            dc_l: DcBlocker::with_cutoff(15.0, sr),
            dc_r: DcBlocker::with_cutoff(15.0, sr),
            body_l: violin_family_body(body_scale, section, sr),
            body_r: if section {
                Some(violin_family_body(body_scale, true, sr))
            } else {
                None
            },
            bow_pressure: bow_pressure.clamp(0.1, 1.0),
            tilt_hz: 1500.0 + 5000.0 * brightness.clamp(0.1, 0.98),
            rosin_noise: rosin_noise.clamp(0.0, 0.5),
        }
    }

    /// Renders one stereo sample. `vib_depth_cents` is the (mod-wheel adjusted) vibrato depth.
    #[inline]
    pub fn next_sample(
        &mut self,
        freq: f32,
        sr: f32,
        bow_env: f32,
        velocity: f32,
        vib_depth_cents: f32,
    ) -> (f32, f32) {
        self.next_with_tilt(freq, sr, bow_env, velocity, vib_depth_cents, 1.0)
    }

    /// A multiplier on the corner frequency of the Helmholtz motion.
    /// This changes contact tone continuously without resetting string phase.
    #[inline]
    pub(crate) fn next_with_tilt(
        &mut self,
        freq: f32,
        sr: f32,
        bow_env: f32,
        velocity: f32,
        vib_depth_cents: f32,
        brightness: f32,
    ) -> (f32, f32) {
        let sr = sr.max(8000.0);
        let freq = freq.clamp(18.0, 0.40 * sr);

        // Bow force/speed: harder bowing sharpens the Helmholtz corners (more brilliance)
        let dynamics = bow_env * (0.35 + 0.65 * velocity) * (0.6 + 0.4 * self.bow_pressure);
        let k = ((dynamics - 0.2) / 0.6).clamp(0.0, 1.0);
        let corner_hz = self.tilt_hz * brightness * (0.25 + 1.15 * k * k.sqrt());
        let rosin_pole = OnePoleLp::coeff_from_cutoff(3200.0, sr);
        // More scratch while the Helmholtz motion is still establishing itself
        let scratch =
            self.rosin_noise * (0.5 + 0.5 * velocity) * (1.0 + 2.5 * (1.0 - bow_env).max(0.0));

        let solo = self.players.len() == 1;
        let mut sum_l = 0.0_f32;
        let mut sum_r = 0.0_f32;
        let mut lead_freq = freq;
        for (i, p) in self.players.iter_mut().enumerate() {
            p.elapsed_samples += 1.0;
            let vib = p.vibrato.next(sr) * vib_depth_cents;
            let gate = if solo {
                1.0
            } else {
                let x = ((p.elapsed_samples - p.onset_samples) / (0.02 * sr)).clamp(0.0, 1.0);
                x * x * (3.0 - 2.0 * x)
            };
            if gate <= 0.0 {
                continue;
            }
            let f = freq * p.detune * (vib * (core::f32::consts::LN_2 / 1200.0)).exp();
            if i == 0 {
                lead_freq = f;
            }
            let dt = PolyBlepOsc::dt(f, sr);
            // Falling sawtooth = Helmholtz bridge force
            let saw = -p.osc.next_sample(Waveform::Saw, dt);
            // Rosin noise bursts at each slip (phase ~0), plus steady bow-hair hiss
            let ph = p.osc.phase();
            let slip_dist = if ph > 0.5 { 1.0 - ph } else { ph };
            let slip_win = (-(slip_dist * 12.0) * (slip_dist * 12.0)).exp();
            // Friction belongs to the individual string. A shared noise
            // source builds a coherent hiss as more desks enter.
            let rosin = p
                .rosin_lp
                .process_pole(p.noise.next_f32_bipolar(), rosin_pole);
            let noise = rosin * scratch * (0.3 + 1.4 * slip_win);

            // Bow reversals briefly take away more brilliance than level.
            // Smooth both ends of the transition.
            p.stroke_phase += p.stroke_step;
            if p.stroke_phase >= 1.0 {
                p.stroke_phase -= 1.0;
                p.stroke_step = 1.0 / (sr * (2.4 + 1.5 * p.noise.next_f32_unipolar()));
            }
            let dist = p.stroke_phase.min(1.0 - p.stroke_phase);
            let u = (1.0 - 35.0 * dist).max(0.0);
            let change = u * u * (3.0 - 2.0 * u);
            let cutoff = (corner_hz * p.pressure * (1.0 - 0.45 * change)).clamp(150.0, 0.45 * sr);
            let corner_pole = OnePoleLp::coeff_from_cutoff(cutoff, sr);
            let rounded = p.corner_lp.process_pole(saw, corner_pole);
            let drive = p.corner_lp2.process_pole(rounded, corner_pole) + noise;
            let d = drive * gate * (0.35 + 0.65 * velocity) * bow_env * (1.0 - 0.25 * change);
            sum_l += d * p.gain_l;
            sum_r += d * p.gain_r;
        }

        if solo {
            // Resonant string loop tracking the played (vibrato) pitch; bow damping keeps it
            // well below self-oscillation
            let w = TAU * lead_freq / sr;
            let b = 0.08;
            let d1 = (sr / lead_freq - fir_phase_delay(b, w)).max(2.0);
            let str_vel = self.delay.read_frac(d1);
            let lp = (1.0 - b) * str_vel + b * self.prev_loop;
            self.prev_loop = str_vel;
            let loop_val = soft_limit(lp * 0.6 + sum_l * 0.25);
            self.delay.write(loop_val);
            let y = self.body_l.process(self.dc_l.process(loop_val)) * Self::BODY_TRIM;
            (y, y)
        } else {
            let norm = 0.5 * Self::BODY_TRIM; // 1 / sqrt(4 players)
            let l = self.body_l.process(self.dc_l.process(sum_l * norm));
            let r = match self.body_r.as_mut() {
                Some(body) => body.process(self.dc_r.process(sum_r * norm)),
                None => l,
            };
            (l, r)
        }
    }
}

/// Aerodynamic / reed / brass lip wind bore type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindType {
    /// Edge-tone air jet (Flute, Piccolo, Shakuhachi, Pan Flute, Ocarina)
    FluteJet,
    /// Cylindrical or conical single reed (Clarinet odd-harmonic / Saxophone full-harmonic)
    SingleReed,
    /// Pinched nasal double reed (Oboe, English Horn, Bassoon, Shanai, Bagpipe)
    DoubleReed,
    /// Flared brass lip reed (Trumpet, Trombone, French Horn, Tuba, Muted Trumpet)
    LipReed,
}

/// Instrument-specific voicing of a wind source: spectral roll-off, its dependence on
/// playing dynamics, bell/tone-hole radiation and the fixed formants of mouthpiece, bore and
/// bell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindVoicing {
    /// Spectral roll-off corner (Hz) of the excitation at mezzo-forte.
    pub tilt_hz: f32,
    /// How strongly dynamics open up the spectrum: 0 = constant timbre, 1 = brass "blare"
    /// (roll-off corner ~0.2x at pp to ~1.8x at ff).
    pub dynamic_tilt: f32,
    /// Radiation high-pass (Hz): bells and tone holes radiate low fundamentals weakly.
    pub radiation_hp_hz: f32,
    /// Base formant resonances `(Hz, Q, gain dB)`; zero-gain entries are ignored. The wind
    /// model shifts their centers and Q with breath pressure and register.
    pub formants: [(f32, f32, f32); 3],
}

impl WindVoicing {
    pub const fn new(
        tilt_hz: f32,
        dynamic_tilt: f32,
        radiation_hp_hz: f32,
        formants: [(f32, f32, f32); 3],
    ) -> Self {
        Self {
            tilt_hz,
            dynamic_tilt,
            radiation_hp_hz,
            formants,
        }
    }
}

/// Evaluates an asymmetric reed/lip flow pulse at `phase` (0..1), band-limited at the
/// abrupt closure edge with a PolyBLEP correction.
///
/// `width` is the open fraction of the cycle, `skew` > 1 opens slowly and snaps shut (a
/// reed/lip closure), and `rounding` > 1 rounds the rise. The pulse opens smoothly from 0
/// and jumps back to 0 at closure, so its harmonics roll off as 1/n like a real flow pulse.
#[inline]
fn flow_pulse_shape(phase: f32, dt: f32, width: f32, skew: f32, rounding: f32) -> f32 {
    let w = width.clamp(0.08, 0.65);
    let valve = if phase < w {
        let x = phase / w;
        let rise = (0.5 * PI * x.powf(skew)).sin().max(0.0);
        rise.powf(rounding)
    } else {
        0.0
    };
    // The flow snaps from 1 to 0 at phase == w; PolyBLEP on a unit step removes the
    // discontinuity's aliasing.
    valve - 0.5 * poly_blep(wrap_phase(phase - w), dt)
}

/// Nonlinear pressure-flow waveform of the generator at `phase` for normalized breath
/// pressure `pressure` (0..1 = pp..ff).
///
/// Reeds and brass lips are pressure-controlled valves: flow rises as the aperture opens
/// and snaps shut at closure, and stronger pressure narrows the open window and drives the
/// valve further into saturation. One asymmetric pulse per cycle carries both even and odd
/// harmonics; the edge-tone flute jet uses a wider, softer pulse whose two tilt low-passes
/// keep it nearly sinusoidal until hard blowing opens it up. The result is not zero-mean;
/// [`WindBoreModel::next_sample`] removes the DC before the bore loop.
#[inline]
fn flow_waveform(
    wind_type: WindType,
    cylindrical_odd: bool,
    phase: f32,
    dt: f32,
    pressure: f32,
) -> f32 {
    let p = pressure.clamp(0.0, 1.0);
    match wind_type {
        WindType::FluteJet => {
            // Edge-tone jet: a wide, soft flow pulse that the two tilt low-passes turn
            // nearly sinusoidal; harder blowing narrows it into more harmonic edge tone.
            let width = 0.44 - 0.18 * p;
            let skew = 1.15 + 0.35 * p;
            let drive = 0.65 + 1.20 * p;
            (drive * flow_pulse_shape(phase, dt, width, skew, 1.20)).tanh()
        }
        WindType::SingleReed if cylindrical_odd => {
            // Cylindrical clarinet bore: keep the excitation half-wave antisymmetric so
            // even partials below the tone-hole lattice cutoff stay suppressed.
            let mut sq = if phase < 0.5 { 1.0 } else { -1.0 };
            sq += poly_blep(phase, dt);
            sq -= poly_blep(wrap_phase(phase + 0.5), dt);
            sq * (0.85 + 0.25 * p)
        }
        WindType::SingleReed => {
            // Conical single reed (saxophone): rounded opening, steep closure, wide pulse.
            let width = 0.32 - 0.15 * p;
            let skew = 1.55 + 0.65 * p;
            let drive = 0.75 + 1.50 * p;
            (drive * flow_pulse_shape(phase, dt, width, skew, 1.15)).tanh()
        }
        WindType::DoubleReed => {
            // Oboe/bassoon double reed: narrow, highly asymmetric pinched flow pulse.
            let width = 0.24 - 0.09 * p;
            let skew = 2.00 + 0.80 * p;
            let drive = 0.85 + 1.70 * p;
            (drive * flow_pulse_shape(phase, dt, width, skew, 1.05)).tanh()
        }
        WindType::LipReed => {
            // Brass lip buzz: broad lip opening that snaps closed, pressure saturates the
            // flow (the brass "blare" grows from this nonlinearity, not only the filter).
            let width = 0.34 - 0.18 * p;
            let skew = 1.35 + 0.75 * p;
            let drive = 0.75 + 1.65 * p;
            (drive * flow_pulse_shape(phase, dt, width, skew, 1.15)).tanh()
        }
    }
}

/// Dynamic formant tracking: higher breath pressure/register tenses the reed/lip and raises
/// the effective formant centers while lowering their Q; soft low-register playing relaxes
/// them downward and sharpens the resonance.
#[inline]
fn formant_motion(pressure: f32, register_oct: f32) -> (f32, f32) {
    let p = pressure.clamp(0.0, 1.0);
    let r = register_oct.clamp(-2.5, 2.5);
    let center_scale = (1.0 + 0.14 * (p - 0.5) + 0.025 * r).clamp(0.80, 1.25);
    let q_scale = (1.0 + 0.30 * (0.5 - p) - 0.05 * r).clamp(0.60, 1.50);
    (center_scale, q_scale)
}

/// Wind instrument model covering flutes, reeds and brass.
///
/// A nonlinear pressure-flow excitation matching the generator physics — asymmetric lip-reed
/// and conical-reed flow pulses, cylindrical clarinet bore (odd harmonics), pinched double
/// reed (narrow pulse), flute jet (soft, few harmonics) — opens up in level and harmonic
/// extension with breath pressure (the brass "blare", reed edge). It excites a light
/// resonant bore loop (attack build-up, odd-mode reinforcement for the clarinet), then the
/// instrument's radiation filter and formants, whose centers/Q track pressure and register.
/// Breath turbulence is pressure-modulated throughout the note (not only at attack), and
/// attack chiff/lip buzz and pitch scoops complete the articulation.
#[derive(Clone, Debug)]
pub struct WindBoreModel {
    wind_type: WindType,
    bore_delay: DelayLine,
    refl_lp: OnePoleLp,
    tilt_lp1: OnePoleLp,
    tilt_lp2: OnePoleLp,
    even_lp: OnePoleLp,
    breath_lp: OnePoleLp,
    breath_mod_lp: OnePoleLp,
    flow_dc: DcBlocker,
    dc_blocker: DcBlocker,
    formants: Option<FormantBank>,
    voicing_body: InstrumentBody,
    phase: f32,
    even_hp: OnePoleLp,
    rng: Rng,
    elapsed: f32,
    cylindrical_odd: bool,
    breath_noise: f32,
    brightness: f32,
    scoop_cents: f32,
    scoop_time: f32,
    formant_mix: f32,
    tilt_hz: f32,
    dynamic_tilt: f32,
}

impl WindBoreModel {
    /// Keeps the raw output inside the voice's linear range after formant gain.
    const OUTPUT_TRIM: f32 = 0.45;

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        wind_type: WindType,
        sr: f32,
        cylindrical_odd: bool,
        breath_noise: f32,
        brightness: f32,
        scoop_cents: f32,
        scoop_time: f32,
        formant: Option<FormantPreset>,
        formant_mix: f32,
        voicing: WindVoicing,
        seed: u64,
    ) -> Self {
        let sr = sr.max(8000.0);
        let max_delay = ((sr / 15.0) as usize).max(512);
        let formants = formant.map(|f| FormantBank::new(f, sr));
        Self {
            wind_type,
            bore_delay: DelayLine::new(max_delay),
            refl_lp: OnePoleLp::new(),
            tilt_lp1: OnePoleLp::new(),
            tilt_lp2: OnePoleLp::new(),
            even_lp: OnePoleLp::new(),
            breath_lp: OnePoleLp::new(),
            breath_mod_lp: OnePoleLp::new(),
            flow_dc: DcBlocker::with_cutoff(12.0, sr),
            dc_blocker: DcBlocker::with_cutoff(15.0, sr),
            formants,
            voicing_body: InstrumentBody::new(voicing.radiation_hp_hz, 0.0, &voicing.formants, sr),
            phase: 0.0,
            even_hp: OnePoleLp::new(),
            rng: Rng::new(seed),
            elapsed: 0.0,
            cylindrical_odd,
            breath_noise: breath_noise.clamp(0.0, 0.8),
            brightness: brightness.clamp(0.1, 1.0),
            scoop_cents: scoop_cents.clamp(-1200.0, 1200.0),
            scoop_time: scoop_time.max(0.005),
            formant_mix: formant_mix.clamp(0.0, 1.0),
            tilt_hz: voicing.tilt_hz.max(100.0),
            dynamic_tilt: voicing.dynamic_tilt.clamp(0.0, 1.0),
        }
    }

    #[inline]
    pub fn next_sample(&mut self, base_freq: f32, sr: f32, breath_env: f32, velocity: f32) -> f32 {
        self.next_with_tilt(base_freq, sr, breath_env, velocity, 1.0)
    }

    #[inline]
    pub(crate) fn next_with_tilt(
        &mut self,
        base_freq: f32,
        sr: f32,
        breath_env: f32,
        velocity: f32,
        tilt: f32,
    ) -> f32 {
        let sr = sr.max(8000.0);
        let dt = 1.0 / sr;
        self.elapsed += dt;

        // Optional expressive pitch scoop on attack (Shakuhachi / Pan Flute / Jazz Brass)
        let freq = if self.scoop_cents.abs() > 0.5 && self.elapsed < self.scoop_time {
            let t = 1.0 - self.elapsed / self.scoop_time;
            let cents = self.scoop_cents * t * t;
            base_freq * 2.0_f32.powf(cents / 1200.0)
        } else {
            base_freq
        };
        let freq = freq.clamp(20.0, 0.40 * sr);

        // Breath pressure / lip tension: higher dynamics open up the spectrum. Within a note
        // this follows the envelope, so attacks bloom from dark to bright like real winds.
        let dynamics = breath_env * (0.35 + 0.65 * velocity);
        let pressure = dynamics.clamp(0.0, 1.0);
        let kd = (dynamics / 0.65).max(0.0).powf(1.8);
        let tilt_scale = (1.0 - self.dynamic_tilt + self.dynamic_tilt * kd).clamp(0.15, 2.2);
        let tilt_hz = (self.tilt_hz * tilt_scale * tilt).clamp(80.0, 0.45 * sr);
        let tilt_pole = OnePoleLp::coeff_from_cutoff(tilt_hz, sr);

        // Slow random breath-pressure flutter: keeps turbulence and the nonlinear flow
        // pulse breathing over the whole note instead of freezing after the attack.
        let flutter = (self
            .breath_mod_lp
            .process_cutoff(self.rng.next_f32_bipolar(), 14.0, sr)
            * 9.0)
            .clamp(-0.7, 0.7);
        let flow_pressure = (pressure * (1.0 + 0.12 * flutter)).clamp(0.0, 1.0);

        // Nonlinear pressure-flow excitation by generator type (one cycle per phase wrap).
        let phase = self.phase;
        let osc_dt = PolyBlepOsc::dt(freq, sr);
        self.phase = wrap_phase(phase + osc_dt);
        let flow_raw = flow_waveform(
            self.wind_type,
            self.cylindrical_odd,
            phase,
            osc_dt,
            flow_pressure,
        );
        // Remove the pulse's DC before the bore loop (asymmetric pulses are unipolar).
        let flow = self.flow_dc.process(flow_raw);

        let mut even_part = 0.0_f32;
        if self.wind_type == WindType::SingleReed && self.cylindrical_odd {
            // Cylindrical bore: odd partials dominate below the tone-hole lattice cutoff
            // (~1.5 kHz); above it the even partials return from this high-passed saw.
            let saw = 1.0 - 2.0 * phase + poly_blep(phase, osc_dt);
            let low = self.even_hp.process_cutoff(saw, 1500.0, sr);
            even_part = (saw - low) * 0.55 + saw * 0.05;
        }
        let mut src = self.tilt_lp1.process_pole(flow, tilt_pole);
        if self.wind_type == WindType::FluteJet {
            // Edge-tone jets are nearly sinusoidal: steeper roll-off
            src = self.tilt_lp2.process_pole(src, tilt_pole);
        }

        let breath_raw = self.rng.next_f32_bipolar();
        let turb_cutoff =
            (1500.0 + self.brightness * 2600.0 + pressure * 2000.0).clamp(400.0, 0.42 * sr);
        let breath_filt = self.breath_lp.process_cutoff(breath_raw, turb_cutoff, sr);
        let drive_amp = breath_env * (0.35 + 0.65 * velocity);

        // Pressure-driven breath turbulence over the whole note: a sustained bed plus an
        // attack chiff (turbulence before the flute jet locks / reed speaks), both scaled by
        // breath pressure and slight pressure flutter.
        let onset = (1.0 - self.elapsed / 0.04).max(0.0);
        let (turb_base, turb_attack) = match self.wind_type {
            WindType::FluteJet => (0.85, 1.15),
            WindType::LipReed => (0.40, 0.85),
            WindType::SingleReed => (0.42, 0.55),
            WindType::DoubleReed => (0.38, 0.50),
        };
        let turb_gain =
            (turb_base + turb_attack * onset) * (0.30 + 0.95 * pressure) * (1.0 + 0.45 * flutter);
        let turbulence = breath_filt * self.breath_noise * turb_gain.max(0.0);
        let excitation = (src + turbulence) * drive_amp;

        // Light resonant bore: reinforces the bore modes and gives a natural build-up.
        // Cylindrical bores reflect with inversion over half a period (odd modes only).
        let lp_hz = match self.wind_type {
            WindType::FluteJet => 1800.0 + self.brightness * 4200.0,
            WindType::SingleReed => 1400.0 + self.brightness * 5500.0 + velocity * 1500.0,
            WindType::DoubleReed => 1800.0 + self.brightness * 5200.0,
            WindType::LipReed => 900.0 + (self.brightness * 0.5 + velocity * 0.5) * 6500.0,
        };
        let lp_pole = OnePoleLp::coeff_from_cutoff(lp_hz, sr);
        let w = TAU * freq / sr;
        let d_lp = if w > 1e-4 {
            (lp_pole * w.sin()).atan2(1.0 - lp_pole * w.cos()) / w
        } else {
            lp_pole / (1.0 - lp_pole).max(1e-4)
        };
        let (period_scale, refl_sign) =
            if self.wind_type == WindType::SingleReed && self.cylindrical_odd {
                (0.5, -1.0)
            } else {
                (1.0, 1.0)
            };
        let d_bore = ((sr / freq) * period_scale - d_lp).max(2.0);
        let bore = self.bore_delay.read_frac(d_bore);
        let refl = self.refl_lp.process_pole(bore, lp_pole) * refl_sign;
        let out = soft_limit(refl * 0.45 + excitation * 0.55);
        self.bore_delay.write(out);

        let lip_buzz = if self.wind_type == WindType::LipReed && self.elapsed < 0.035 {
            (1.0 - self.elapsed / 0.035) * 0.12 * drive_amp * breath_raw
        } else {
            0.0
        };

        let even = if self.cylindrical_odd {
            self.even_lp.process_pole(even_part, tilt_pole) * drive_amp * 1.8
        } else {
            0.0
        };
        let register_oct = (freq / 440.0).log2();
        let (formant_center, formant_q) = formant_motion(pressure, register_oct);
        let clean = self.dc_blocker.process(out + lip_buzz + even);
        let voiced = self
            .voicing_body
            .process_morph(clean, formant_center, formant_q);
        let y = if let Some(ref mut fmt) = self.formants {
            let f_out = fmt.process_morph(voiced, formant_center, formant_q);
            voiced * (1.0 - self.formant_mix) + f_out * self.formant_mix * 1.4
        } else {
            voiced
        };
        // Flow pulses have a high crest factor; restore RMS level after the bore soft-limiter
        // so the nonlinear pressure-flow shape is not flattened by it at normal dynamics.
        let makeup = match self.wind_type {
            WindType::FluteJet => 1.80,
            WindType::SingleReed if self.cylindrical_odd => 1.0,
            WindType::SingleReed => 2.05,
            WindType::DoubleReed => 2.30,
            WindType::LipReed => 1.80,
        };
        y * Self::OUTPUT_TRIM * makeup
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Harmonic centroid (in harmonic numbers), high-partial fraction (h >= 10) and
    /// positive/negative excursion asymmetry of one period of a flow waveform.
    fn flow_metrics(wind_type: WindType, pressure: f32) -> (f32, f32, f32, f32) {
        let n = 2048usize;
        let dt = 1.0 / n as f32;
        let samples: Vec<f32> = (0..n)
            .map(|k| flow_waveform(wind_type, false, k as f32 * dt, dt, pressure))
            .collect();
        let mean = samples.iter().sum::<f32>() / n as f32;
        let mut total = 0.0_f32;
        let mut weighted = 0.0_f32;
        let mut high = 0.0_f32;
        let mut even = 0.0_f32;
        for h in 1..=32usize {
            let w = TAU * h as f32 / n as f32;
            let (mut re, mut im) = (0.0_f32, 0.0_f32);
            for (k, &x) in samples.iter().enumerate() {
                let (s, c) = (w * k as f32).sin_cos();
                re += (x - mean) * c;
                im -= (x - mean) * s;
            }
            let p = re * re + im * im;
            total += p;
            weighted += h as f32 * p;
            if h >= 10 {
                high += p;
            }
            if h % 2 == 0 {
                even += p;
            }
        }
        let pos = samples.iter().fold(f32::MIN, |m, &x| m.max(x)) - mean;
        let neg = mean - samples.iter().fold(f32::MAX, |m, &x| m.min(x));
        (
            weighted / total.max(1e-20),
            high / total.max(1e-20),
            even / total.max(1e-20),
            pos / neg.max(1e-6),
        )
    }

    #[test]
    fn wind_flow_excitation_extends_harmonics_and_asymmetry_with_pressure() {
        for wind_type in [
            WindType::FluteJet,
            WindType::SingleReed,
            WindType::DoubleReed,
            WindType::LipReed,
        ] {
            let (cent_lo, high_lo, even_lo, asym_lo) = flow_metrics(wind_type, 0.25);
            let (cent_hi, high_hi, even_hi, asym_hi) = flow_metrics(wind_type, 0.95);
            assert!(
                cent_hi > cent_lo * 1.15,
                "{wind_type:?} harmonic centroid should rise with pressure: {cent_lo} -> {cent_hi}"
            );
            assert!(
                high_hi > high_lo * 1.05,
                "{wind_type:?} high partials should extend with pressure: {high_lo} -> {high_hi}"
            );
            assert!(
                even_hi > even_lo * 1.02,
                "{wind_type:?} flow pulse should become more asymmetric: even {even_lo} -> {even_hi}"
            );
            assert!(
                asym_hi > asym_lo * 1.10,
                "{wind_type:?} pulse asymmetry should grow with pressure: {asym_lo} -> {asym_hi}"
            );
        }
        // The cylindrical clarinet excitation must stay half-wave antisymmetric (odd modes).
        let n = 2048usize;
        let dt = 1.0 / n as f32;
        for p in [0.25_f32, 0.95] {
            let mut odd = 0.0_f32;
            let mut even = 0.0_f32;
            for k in 0..n {
                let ph = k as f32 * dt;
                let a = flow_waveform(WindType::SingleReed, true, ph, dt, p);
                let b = flow_waveform(WindType::SingleReed, true, wrap_phase(ph + 0.5), dt, p);
                odd += a * a;
                even += (a + b) * (a + b);
            }
            assert!(even < odd * 0.02, "cylindrical reed leaked even partials");
        }
    }

    fn dominant_hz(samples: &[f32], sr: f32, expected: f32) -> f32 {
        let f_lo = expected * 0.97;
        let f_hi = expected * 1.03;
        let steps = 24;
        let n = samples.len() as f32;
        let mut best_f = expected;
        let mut best = -1.0_f32;
        for i in 0..=steps {
            let f = f_lo + (f_hi - f_lo) * i as f32 / steps as f32;
            let w = TAU * f / sr;
            let (mut re, mut im) = (0.0_f32, 0.0_f32);
            for (k, &x) in samples.iter().enumerate() {
                let win = 0.5 * (1.0 - (TAU * k as f32 / n).cos());
                let (s, c) = (w * k as f32).sin_cos();
                re += x * win * c;
                im -= x * win * s;
            }
            let mag = re * re + im * im;
            if mag > best {
                best = mag;
                best_f = f;
            }
        }
        best_f
    }

    #[test]
    fn wind_bore_is_stable_and_in_tune_across_types_and_velocity() {
        let sr = 44100.0_f32;
        let configs = [
            (WindType::FluteJet, false),
            (WindType::SingleReed, false),
            (WindType::SingleReed, true),
            (WindType::DoubleReed, false),
            (WindType::LipReed, false),
        ];
        let voicing = WindVoicing::new(
            1300.0,
            0.7,
            120.0,
            [(900.0, 2.0, 4.0), (2200.0, 2.5, 2.0), (0.0, 1.0, 0.0)],
        );
        for &(wind_type, cylindrical_odd) in &configs {
            for &freq in &[220.0_f32, 587.33] {
                for &vel in &[0.25_f32, 1.0] {
                    let mut m = WindBoreModel::new(
                        wind_type,
                        sr,
                        cylindrical_odd,
                        0.2,
                        0.75,
                        0.0,
                        0.02,
                        Some(FormantPreset::Nasal),
                        0.35,
                        voicing,
                        17,
                    );
                    let n = (0.55 * sr) as usize;
                    let mut out = Vec::with_capacity(n);
                    for i in 0..n {
                        let t = i as f32 / sr;
                        let env = (t / 0.025).min(1.0);
                        let y = m.next_sample(freq, sr, env, vel);
                        assert!(
                            y.is_finite(),
                            "{wind_type:?} f={freq} vel={vel} produced non-finite sample"
                        );
                        assert!(y.abs() < 2.0, "{wind_type:?} blew up: {y}");
                        out.push(y);
                    }
                    let steady = &out[(0.25 * sr) as usize..];
                    let level = rms(steady);
                    assert!(level > 0.003, "{wind_type:?} too quiet: {level}");
                    let mean = steady.iter().sum::<f32>() / steady.len() as f32;
                    assert!(
                        mean.abs() < 0.02 * level,
                        "{wind_type:?} DC drift: mean={mean} rms={level}"
                    );
                    let window = &steady[..4096.min(steady.len())];
                    let measured = dominant_hz(window, sr, freq);
                    let rel_err = ((measured - freq) / freq).abs();
                    assert!(
                        rel_err < 0.015,
                        "{wind_type:?} f={freq} vel={vel}: measured {measured} Hz (err {:.2}%)",
                        rel_err * 100.0
                    );
                }
            }
        }
    }

    fn render_wind(
        wind_type: WindType,
        breath_noise: f32,
        breath_env: f32,
        velocity: f32,
        seed: u64,
    ) -> Vec<f32> {
        let sr = 44100.0_f32;
        let voicing = WindVoicing::new(1200.0, 0.5, 0.0, [(0.0, 1.0, 0.0); 3]);
        let mut m = WindBoreModel::new(
            wind_type,
            sr,
            false,
            breath_noise,
            0.7,
            0.0,
            0.02,
            None,
            0.0,
            voicing,
            seed,
        );
        let n = (0.9 * sr) as usize;
        (0..n)
            .map(|_| m.next_sample(440.0, sr, breath_env, velocity))
            .collect()
    }

    fn diff_rms(a: &[f32], b: &[f32]) -> f32 {
        let d: Vec<f32> = a.iter().zip(b.iter()).map(|(&x, &y)| x - y).collect();
        rms(&d)
    }

    #[test]
    fn wind_turbulence_sustains_and_scales_with_pressure() {
        let sr = 44100.0_f32;
        let clean = render_wind(WindType::FluteJet, 0.0, 1.0, 1.0, 41);
        let noisy = render_wind(WindType::FluteJet, 0.6, 1.0, 1.0, 41);
        let late = (0.45 * sr) as usize..(0.85 * sr) as usize;
        let attack = 0..(0.04 * sr) as usize;
        let late_noise = diff_rms(&clean[late.clone()], &noisy[late.clone()]);
        let attack_noise = diff_rms(&clean[attack.clone()], &noisy[attack]);
        assert!(
            late_noise > 0.003,
            "sustained turbulence should be audible: rms={late_noise}"
        );
        assert!(
            late_noise > attack_noise * 0.2,
            "turbulence should persist after attack: attack={attack_noise} late={late_noise}"
        );

        // Noise-only residual scales with breath pressure over time.
        let low_clean = render_wind(WindType::LipReed, 0.0, 0.4, 1.0, 43);
        let low_noisy = render_wind(WindType::LipReed, 0.5, 0.4, 1.0, 43);
        let high_clean = render_wind(WindType::LipReed, 0.0, 1.0, 1.0, 43);
        let high_noisy = render_wind(WindType::LipReed, 0.5, 1.0, 1.0, 43);
        let low_res = diff_rms(&low_clean[late.clone()], &low_noisy[late.clone()]);
        let high_res = diff_rms(&high_clean[late.clone()], &high_noisy[late]);
        assert!(
            high_res > low_res * 1.5,
            "turbulence should grow with pressure: low={low_res} high={high_res}"
        );
    }

    #[test]
    fn wind_formant_response_moves_with_velocity_and_register() {
        let (c_soft, q_soft) = formant_motion(0.25, -1.0);
        let (c_loud, q_loud) = formant_motion(0.95, -1.0);
        assert!(c_loud > c_soft * 1.05);
        assert!(q_loud < q_soft * 0.90);
        let (c_lo_reg, q_lo_reg) = formant_motion(0.6, -2.0);
        let (c_hi_reg, q_hi_reg) = formant_motion(0.6, 2.0);
        assert!(c_hi_reg > c_lo_reg * 1.08);
        assert!(q_hi_reg < q_lo_reg * 0.90);

        // A voicing formant at 1200 Hz is probed at 1100 Hz: soft/low-register playing
        // keeps its center near the probe (stronger response); loud/high-register playing
        // shifts the center up and lowers Q (weaker response at the probe).
        let sr = 44100.0_f32;
        let probe = 1100.0_f32;
        let response = |pressure: f32, register: f32| {
            let (center, q) = formant_motion(pressure, register);
            let mut body = InstrumentBody::new(0.0, 0.0, &[(1200.0, 6.0, 12.0)], sr);
            let n = (0.2 * sr) as usize;
            let mut sum = 0.0_f32;
            for i in 0..n {
                let x = (TAU * probe * i as f32 / sr).sin();
                let y = body.process_morph(x, center, q);
                if i >= n / 2 {
                    sum += y * y;
                }
            }
            (sum / (n / 2) as f32).sqrt()
        };
        let soft = response(0.25, -1.0);
        let loud = response(0.95, 2.0);
        assert!(
            soft > loud * 1.15,
            "formant response should move with velocity/register: soft={soft} loud={loud}"
        );
    }

    fn render_plucked(seed: u64, freq: f32, sr: f32, seconds: f32) -> Vec<f32> {
        let mut s = PluckedStringModel::new(
            freq,
            sr,
            0.9,
            0.22,
            0.78,
            1.8,
            0.08,
            0.2,
            0.0,
            [(200.0, 3.0, 0.3), (450.0, 4.0, 0.2), (0.0, 1.0, 0.0)],
            0.8,
            0.25,
            seed,
        );
        let n = (seconds * sr) as usize;
        (0..n).map(|_| s.next_sample(freq, sr)).collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples.iter().map(|&x| (x as f64) * (x as f64)).sum();
        (sum / samples.len() as f64).sqrt() as f32
    }

    #[test]
    fn plucked_string_is_tuned_and_decays() {
        let sr = 44100.0;
        let mut s = PluckedStringModel::new(
            440.0,
            sr,
            0.9,
            0.22,
            0.78,
            1.8,
            0.08,
            0.2,
            0.0,
            [(200.0, 3.0, 0.3), (450.0, 4.0, 0.2), (0.0, 1.0, 0.0)],
            0.8,
            0.25,
            11,
        );
        let mut peak = 0.0_f32;
        for _ in 0..44100 {
            let y = s.next_sample(440.0, sr);
            assert!(y.is_finite());
            peak = peak.max(y.abs());
        }
        assert!(peak > 0.05);
        s.release();
        for _ in 0..22050 {
            s.next_sample(440.0, sr);
        }
        assert!(s.next_sample(440.0, sr).abs() < 0.02);
    }

    #[test]
    fn plucked_string_sympathetic_beat_survives_cents_bounds() {
        let sr = 44100.0;
        for (freq, upper_hz) in [(55.0_f32, 0.39_f32), (220.0, 1.55)] {
            let mut min_beat = f32::INFINITY;
            let mut max_beat = 0.0_f32;
            for seed in 1..=128 {
                let mut string = PluckedStringModel::new(
                    freq,
                    sr,
                    0.8,
                    0.18,
                    0.7,
                    2.0,
                    0.1,
                    0.25,
                    0.0,
                    [(180.0, 3.0, 0.3), (420.0, 3.8, 0.28), (1100.0, 2.4, 0.16)],
                    0.75,
                    0.3,
                    seed,
                );
                string.next_sample(freq, sr);
                let sym_hz = string.sym_rot_im.atan2(string.sym_rot_re) * sr / TAU;
                let beat_hz = (sym_hz - string.cached_freq).abs();
                assert!(
                    (0.34..upper_hz).contains(&beat_hz),
                    "{freq} Hz, seed {seed}: {beat_hz} Hz"
                );
                min_beat = min_beat.min(beat_hz);
                max_beat = max_beat.max(beat_hz);
            }
            if freq == 220.0 {
                assert!(
                    max_beat - min_beat > 0.8,
                    "seeds produced too little pitch variation"
                );
            }
        }
    }

    #[test]
    fn plucked_string_seed_changes_attack_and_sustain() {
        let sr = 44100.0;
        let a = render_plucked(11, 220.0, sr, 1.0);
        let b = render_plucked(7919, 220.0, sr, 1.0);
        for (label, lo, hi) in [
            ("attack", 0.0_f32, 0.15_f32),
            ("sustain", 0.40_f32, 0.90_f32),
        ] {
            let (lo, hi) = ((lo * sr) as usize, (hi * sr) as usize);
            let sa = rms(&a[lo..hi]);
            let diff: Vec<f32> = a[lo..hi]
                .iter()
                .zip(&b[lo..hi])
                .map(|(x, y)| x - y)
                .collect();
            let rel = rms(&diff) / sa.max(1e-6);
            assert!(
                rel > 0.02,
                "{label} is too seed-invariant: relative difference {rel:.4}"
            );
        }
    }

    #[test]
    fn plucked_string_same_seed_is_deterministic() {
        let sr = 44100.0;
        let a = render_plucked(424242, 196.0, sr, 0.6);
        let b = render_plucked(424242, 196.0, sr, 0.6);
        assert_eq!(a, b);
    }

    #[test]
    fn plucked_string_stays_finite_and_bounded_over_long_render() {
        let sr = 44100.0;
        let cases = [
            (1_u64, 55.0_f32, 1.0_f32, 0.0_f32, 0.99_f32, 3.0_f32),
            (2, 440.0, 1.0, 0.0, 0.99, 2.5),
            (3, 1760.0, 0.9, 0.4, 0.9, 4.0),
            (4, 82.4, 0.5, 0.8, 0.5, 0.2),
        ];
        for (seed, freq, vel, buzz, brightness, rt60) in cases {
            let mut s = PluckedStringModel::new(
                freq,
                sr,
                vel,
                0.18,
                brightness,
                rt60,
                0.1,
                0.25,
                buzz,
                [(180.0, 3.0, 0.3), (420.0, 3.8, 0.28), (1100.0, 2.4, 0.16)],
                0.75,
                0.3,
                seed,
            );
            let mut peak = 0.0_f32;
            let frames = (8.0 * sr) as usize;
            for i in 0..frames {
                if i == (4.0 * sr) as usize {
                    s.release();
                }
                let y = s.next_sample(freq, sr);
                assert!(y.is_finite(), "seed {seed} produced non-finite output");
                peak = peak.max(y.abs());
            }
            assert!(peak > 0.001, "seed {seed} produced silence");
            assert!(
                peak <= 1.5,
                "seed {seed} / {freq} Hz exceeded bound: peak={peak}"
            );
        }
    }
}
