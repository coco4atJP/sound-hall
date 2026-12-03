//! The shared soundboard: every string of the piano drives one bridge, and the board
//! radiates their summed force. Its response is a dense set of plate modes (≈1 every 14 Hz,
//! loss factor rising with frequency) seen from two microphone positions, built once per
//! sample rate and applied by FFT convolution. Also produces the pedal mechanism noises.

use super::convolver::StereoConvolver;
use crate::dsp::filter::DcBlocker;
use crate::dsp::math::Rng;

/// Length of the synthesised board response (s).
const IR_SECONDS: f32 = 0.9;
/// Average plate-mode spacing (Hz).
const MODE_SPACING: f32 = 14.0;

/// Average magnitude of the force→pressure transfer: the board barely radiates below its
/// first modes (the lowest fundamentals are heard through their partials), is broadly flat
/// through the middle with a warm low-mid region, and rolls off in the top octaves.
pub fn radiation_target(f: f32) -> f32 {
    let x = (f / 100.0).powi(2);
    let lo = x / (1.0 + x);
    let hi = 1.0 / (1.0 + (f / 6000.0).powi(2)).sqrt();
    let air = 1.0 / (1.0 + (f / 9000.0).powi(4)).sqrt();
    let warm = 1.0 + 0.25 * (-(f / 260.0).ln().powi(2) / 0.6).exp();
    lo * hi * air * warm
}

/// Synthesises the (left, right) soundboard impulse responses for `sr`.
pub fn soundboard_ir(sr: f32) -> (Vec<f32>, Vec<f32>) {
    let len = (IR_SECONDS * sr) as usize;
    let mut ir_l = vec![0.0_f64; len];
    let mut ir_r = vec![0.0_f64; len];
    let mut rng = Rng::new(0x500B_0A2D);
    let fmax = 0.45 * sr;
    // Three layers: the board's own plate modes, a denser, more damped layer for the rim,
    // case and air cavity, and a heavily overlapped layer standing for the board's
    // near-field radiation, which keeps a single note from falling into a deep notch.
    let layers = [
        (MODE_SPACING, 1.0_f32, 1.0_f32),
        (MODE_SPACING / 3.0, 2.5, 0.45),
        (MODE_SPACING / 2.0, 10.0, 0.6),
    ];
    for &(spacing, eta_scale, weight) in &layers {
        let density = 1.0 / spacing;
        let mut f = 40.0 + spacing * rng.next_f32_unipolar();
        while f < fmax {
            // Loss factor: strings, rim and radiation load the board heavily in the bass.
            let eta = eta_scale * (0.03 + 0.03 * (100.0 / f).powf(0.7) + 0.01 * f / 1000.0);
            let sigma = core::f32::consts::PI * eta * f;
            let a = radiation_target(f) * (sigma / density).sqrt() * weight;
            // Mode amplitudes scatter less than a Gaussian would: a real board's mobility
            // swings by roughly ±10 dB, not into the bottomless notches of a random field.
            let g1 = (0.65 + 0.7 * rng.next_f32_unipolar()) * rng.next_f32_bipolar().signum();
            let g2 = (0.65 + 0.7 * rng.next_f32_unipolar()) * rng.next_f32_bipolar().signum();
            // Two spaced microphones: correlated in the bass, partly independent above, but
            // never so independent that the mono sum develops deep holes.
            let rho = 0.55 + 0.35 / (1.0 + (f / 250.0).powi(2));
            let al = (a * g1) as f64;
            let ar = (a * (rho * g1 + (1.0 - rho * rho).sqrt() * g2)) as f64;
            let phase = 0.6 * rng.next_f32_bipolar() as f64;
            let n = ((9.0 / sigma * sr) as usize).min(len);
            let w = 2.0 * core::f64::consts::PI * f as f64 / sr as f64;
            let decay = (-(sigma as f64) / sr as f64).exp();
            let (rot_re, rot_im) = (decay * w.cos(), decay * w.sin());
            let (mut zr, mut zi) = (phase.cos(), phase.sin());
            for i in 0..n {
                ir_l[i] += al * zr;
                ir_r[i] += ar * zr;
                let t = zr * rot_re - zi * rot_im;
                zi = zr * rot_im + zi * rot_re;
                zr = t;
            }
            f += spacing * (0.4 + 1.2 * rng.next_f32_unipolar());
        }
    }
    // Gentle fade over the last quarter, then unit energy per channel.
    let fade_start = len * 3 / 4;
    for i in fade_start..len {
        let t = (i - fade_start) as f64 / (len - fade_start) as f64;
        let g = 0.5 * (1.0 + (core::f64::consts::PI * t).cos());
        ir_l[i] *= g;
        ir_r[i] *= g;
    }
    let norm = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>()).sqrt().max(1e-12);
    let k = 2.0 / (norm(&ir_l) + norm(&ir_r));
    (
        ir_l.iter().map(|&x| (x * k) as f32).collect(),
        ir_r.iter().map(|&x| (x * k) as f32).collect(),
    )
}

/// Shared soundboard with pedal-mechanism noises.
pub struct Soundboard {
    conv: StereoConvolver,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    rng: Rng,
    sr: f32,
    noise_left: u32,
    noise_total: u32,
    noise_amp: f32,
    noise_k: f32,
    lp1: f32,
    lp2: f32,
}

impl Soundboard {
    pub fn new(sr: f32) -> Self {
        let (l, r) = soundboard_ir(sr);
        Self {
            conv: StereoConvolver::new(&l, &r),
            dc_l: DcBlocker::with_cutoff(12.0, sr),
            dc_r: DcBlocker::with_cutoff(12.0, sr),
            rng: Rng::new(0x000F_EDA1),
            sr,
            noise_left: 0,
            noise_total: 1,
            noise_amp: 0.0,
            noise_k: 0.0,
            lp1: 0.0,
            lp2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.conv.reset();
        self.dc_l.reset();
        self.dc_r.reset();
        self.noise_left = 0;
        self.lp1 = 0.0;
        self.lp2 = 0.0;
    }

    /// Sustain pedal moved: the damper rail lifts (soft thud) or drops back onto the strings
    /// (a firmer thud). The noise is fed through the board like any other excitation.
    pub fn pedal(&mut self, down: bool) {
        self.noise_total = (if down { 0.07 } else { 0.05 } * self.sr) as u32;
        self.noise_left = self.noise_total;
        self.noise_amp = if down { 0.006 } else { 0.009 };
        let fc = if down { 110.0 } else { 160.0 };
        self.noise_k = 1.0 - (-2.0 * core::f32::consts::PI * fc / self.sr).exp();
    }

    /// Bridge-force bus in, radiated sound out.
    #[inline]
    pub fn process(&mut self, xl: f32, xr: f32) -> (f32, f32) {
        let mut n = 0.0;
        if self.noise_left > 0 {
            let ph = 1.0 - self.noise_left as f32 / self.noise_total as f32;
            let env = (core::f32::consts::PI * ph).sin() * (1.0 - ph);
            let x = self.rng.next_f32_bipolar();
            self.lp1 += self.noise_k * (x - self.lp1);
            self.lp2 += self.noise_k * (self.lp1 - self.lp2);
            n = self.lp2 * env * self.noise_amp;
            self.noise_left -= 1;
        }
        let (l, r) = self.conv.process(xl + n, xr + n);
        (self.dc_l.process(l), self.dc_r.process(r))
    }
}
