//! The strings and hammer of one piano key, simulated as exact modes.
//!
//! Each partial `n` of a stiff string has frequency `n·f0·√(1+B n²)` and its own decay.
//! The unison strings of a key share one bridge: the in-phase motion of the strings pushes
//! the bridge hard and dies fast (the "prompt" sound), while slightly mistuned strings drift
//! out of phase into a slowly decaying "aftersound" (Weinreich). For every partial the
//! coupled `N×N` unison system is diagonalised once per note, so the double decay and the
//! beating come out of the physics instead of an envelope. A weaker second (horizontal)
//! polarisation adds the slow tail that even single bass strings show.
//!
//! All modes share one input, the hammer force, so each mode is stored in a normalised form
//! `ψ' = λψ + F` with complex output weights for the bridge force and for the string
//! displacement under the hammer.

use super::params::NoteParams;
use crate::dsp::complex::C64;
use crate::dsp::filter::BiquadResonator;
use crate::dsp::math::Rng;

/// Hammer–string contact is integrated at this multiple of the sample rate.
const OVERSAMPLE: usize = 4;
/// The hammer is followed for this long after the first contact (s) to catch re-strikes.
const HAMMER_WINDOW: f32 = 0.03;
/// Modes this far below the note's initial level are dropped (−72 dB).
const CULL_REL: f32 = 2.5e-4;
/// The note ends when its total amplitude falls below this fraction of its start (−90 dB)
/// or below the absolute floor.
const END_REL: f32 = 3.0e-5;
const END_ABS: f32 = 2.0e-6;
const CULL_INTERVAL: u32 = 256;
/// Spread of the hammer's blow over the strings of a unison (± fraction).
const UNISON_HIT_SPREAD: f64 = 0.25;

/// Action-noise level per unit of hammer momentum, per register (calibrated so the noises
/// sit roughly 30 dB under the strings in the bass and 17 dB under them in the top octave).
fn action_noise_scale(note: f32) -> f32 {
    super::params::interp_log(
        note,
        &[
            (21.0, 800.0),
            (48.0, 3100.0),
            (60.0, 5500.0),
            (72.0, 9400.0),
            (84.0, 13200.0),
            (96.0, 17800.0),
            (108.0, 18000.0),
        ],
    )
}
/// Extra level of the body knock (the key's blow heard through the case and soundboard, below
/// the string's fundamental) per register, fitted to the energy below the fundamental in the
/// first 80 ms of the reference recordings: from the middle up a real grand's attack carries
/// a wooden "tock" only 5–20 dB under the strings.
fn body_knock_gain(note: f32) -> f32 {
    super::params::interp_log(
        note,
        &[
            (48.0, 1.0),
            (60.0, 4.0),
            (72.0, 3.0),
            (84.0, 4.0),
            (96.0, 2.4),
            (108.0, 14.0),
        ],
    )
}
/// Bridge force (N) to output scale.
pub const OUTPUT_SCALE: f32 = 0.01;

#[derive(Clone, Copy, Debug)]
struct Hammer {
    y: f32,
    v: f32,
    mass: f32,
    k: f32,
    p: f32,
    /// Samples since the strike.
    t: u32,
    in_contact: bool,
    /// Sub-steps without force while in contact mode.
    idle: u32,
    peak_force: f32,
    hyst: f32,
    /// Felt compression term δ^p at the previous sub-step (for the hysteresis).
    prev_dp: f32,
}

/// Sound of a key: strings, hammer, phantom partials and mechanical noises.
pub struct PianoNote {
    p: NoteParams,
    sr: f32,
    // Mode bank (structure of arrays).
    rot_re: Vec<f32>,
    rot_im: Vec<f32>,
    sub_re: Vec<f32>,
    sub_im: Vec<f32>,
    z_re: Vec<f32>,
    z_im: Vec<f32>,
    wc_re: Vec<f32>,
    wc_im: Vec<f32>,
    wo_re: Vec<f32>,
    wo_im: Vec<f32>,
    sigma: Vec<f32>,
    omega: Vec<f32>,
    damp_sigma: Vec<f32>,
    id: Vec<u32>,

    hammer: Option<Hammer>,
    /// Diagnostics of the last blow: peak felt force (N) and contact time (samples).
    last_peak_force: f32,
    last_contact: u32,
    bend: f32,
    released: bool,
    damper_on: bool,
    damper_delay: u32,
    cull_count: u32,
    ref_amp: f32,
    amp: f32,
    level: f32,
    finished: bool,

    phantom_a: BiquadResonator,
    cull_scratch: Vec<f32>,
    phantom_b: BiquadResonator,
    rng: Rng,
    thump_left: u32,
    thump_total: u32,
    thump_amp: f32,
    thump_lp1: f32,
    thump_lp2: f32,
    thump_k: f32,
    knock_left: u32,
    knock_total: u32,
    knock_amp: f32,
    knock_bp: BiquadResonator,
    dnoise_left: u32,
    dnoise_total: u32,
    dnoise_amp: f32,
    dnoise_bp: BiquadResonator,
}

/// One mode of the bank before conversion to f32 arrays.
struct ModeDesign {
    id: u32,
    sigma: f64,
    omega: f64,
    wc: C64,
    wo: C64,
}

/// Eigenvalues of `diag(λ) + c·11ᵀ` (rank-one coupled unison, n <= 3) by Durand–Kerner.
fn coupled_eigen(lambda: &[C64], c: C64) -> ([C64; 3], usize) {
    let n = lambda.len().min(3);
    if n == 0 {
        return ([C64::default(); 3], 0);
    }
    if n == 1 {
        let mut out = [C64::default(); 3];
        out[0] = lambda[0] + c;
        return (out, 1);
    }
    // Work around the mean to keep the numbers small.
    let mean = lambda[..n]
        .iter()
        .fold(C64::default(), |a, &b| a + b)
        .scale(1.0 / n as f64);
    let mut lam = [C64::default(); 3];
    for i in 0..n {
        lam[i] = lambda[i] - mean;
    }
    let poly = |m: C64| {
        let mut prod = C64::new(1.0, 0.0);
        for &l in &lam[..n] {
            prod = prod * (m - l);
        }
        let mut sum = C64::default();
        for i in 0..n {
            let mut t = C64::new(1.0, 0.0);
            for (j, &l) in lam[..n].iter().enumerate() {
                if j != i {
                    t = t * (m - l);
                }
            }
            sum = sum + t;
        }
        prod - c * sum
    };
    let spread = lam[..n]
        .iter()
        .map(|l| l.abs())
        .fold(c.abs(), f64::max)
        .max(1e-9);
    let mut roots = [C64::default(); 3];
    for (k, r) in roots[..n].iter_mut().enumerate() {
        let a = 0.4 + 2.0 * core::f64::consts::PI * k as f64 / n as f64;
        *r = C64::new(a.cos(), a.sin()).scale(spread * 0.9);
    }
    for _ in 0..200 {
        let mut delta = 0.0_f64;
        for k in 0..n {
            let mut den = C64::new(1.0, 0.0);
            for j in 0..n {
                if j != k {
                    den = den * (roots[k] - roots[j]);
                }
            }
            if den.abs() < 1e-30 {
                continue;
            }
            let step = poly(roots[k]) / den;
            roots[k] = roots[k] - step;
            delta = delta.max(step.abs());
        }
        if delta < spread * 1e-13 {
            break;
        }
    }
    for r in &mut roots[..n] {
        *r = *r + mean;
    }
    (roots, n)
}

fn design_modes(p: &NoteParams) -> Vec<ModeDesign> {
    let n_str = p.strings.max(1);
    let f0 = p.f0 as f64;
    let mass = (p.mu * p.length) as f64 * 0.5; // modal mass of one string
    let beta = p.strike as f64;
    let mut rng = Rng::new(p.seed ^ 0xC0FF_EE00);
    // The hammer never meets the two or three strings of a unison exactly equally (string
    // levelling, felt wear): each string takes its own share of the blow. Besides being
    // real, this keeps the mistuned strings from cancelling one another completely when
    // they drift out of phase, so the beats breathe instead of punching holes in the tone.
    let mut hit = [1.0_f64; 3];
    if n_str > 1 {
        let mut hr = Rng::new(p.seed ^ 0x004A_33E7);
        for h in hit.iter_mut().take(n_str) {
            *h = 1.0 + UNISON_HIT_SPREAD * hr.next_f32_bipolar() as f64;
        }
        let mean = hit[..n_str].iter().sum::<f64>() / n_str as f64;
        for h in hit.iter_mut().take(n_str) {
            *h /= mean;
        }
    }
    let mut modes = Vec::new();
    let t60_f0 = p.t60_f0.max(0.05) as f64;
    // Measured spectral balance: each partial is heard at the bridge with the level the
    // recordings of a real instrument give it, relative to the model.
    let spectrum = p.spectrum.map(|s| s.curve(p.note as f32, p.velocity));
    for n in 1..2000u32 {
        let nf = n as f64;
        let fn_ = nf * f0 * (1.0 + p.inharm as f64 * nf * nf).sqrt();
        if fn_ > p.f_limit as f64 {
            break;
        }
        // Bridge admittance varies from partial to partial with the soundboard's modes.
        let nu = 0.6 + 0.8 * rng.next_f32_unipolar() as f64;
        let pull = 0.3 * rng.next_f32_bipolar() as f64;
        let phi = (core::f64::consts::PI * nf * beta).sin();
        if phi.abs() < 1e-4 {
            continue;
        }
        let inv_t60 = 1.0 / t60_f0 + p.hf_loss as f64 * (fn_ * fn_ - f0 * f0).max(0.0);
        let sigma_s = 6.9078 * inv_t60;
        let omega = 2.0 * core::f64::consts::PI * fn_;
        let in_gain = phi / (mass * omega);
        // Bridge force of partial n: T·(nπ/L)·y, alternating sign along the series.
        let sign = if n % 2 == 1 { 1.0 } else { -1.0 };
        let heard = spectrum.as_ref().map_or(1.0, |c| c.gain(fn_ as f32) as f64);
        let eta =
            sign * 4.0 * core::f64::consts::PI * (p.mu * p.length) as f64 * f0 * f0 * nf * heard;

        // Coupled unison strings: λ_i = −σ + iω(1+d_i), coupling c on all pairs.
        // The bridge drains energy through the soundboard's (resistive) admittance, once per
        // round trip of the wave, so its loss rate is the same for every partial (scaling it
        // with the string's own frequency-dependent losses would kill the upper partials like
        // a plucked gut string). Its rate is measured, not derived from the string's loss.
        let sig_c = p.bridge_sigma as f64 * nu / n_str as f64;
        let c = C64::new(-sig_c, sig_c * pull);
        let n_clamped = n_str.min(3);
        let mut lambda = [C64::default(); 3];
        for (i, slot) in lambda[..n_clamped].iter_mut().enumerate() {
            let r = 2.0_f64.powf(p.detune_cents[i] as f64 / 1200.0);
            *slot = C64::new(-sigma_s, omega * r);
        }
        let (eig_arr, eig_len) = coupled_eigen(&lambda[..n_clamped], c);
        for (k, &mu) in eig_arr[..eig_len].iter().enumerate() {
            // Eigenvector v_i = 1/(μ − λ_i) (the system is complex symmetric, so it is also
            // the left eigenvector). With hammer weights h, the mode is driven by (hᵀv) and
            // heard at the bridge through (1ᵀv) and under the hammer through (hᵀv), each over
            // vᵀv; the ratios do not depend on the scale of v.
            let mut one_v = C64::default();
            let mut h_v = C64::default();
            let mut v_v = C64::default();
            for (i, &l) in lambda[..n_clamped].iter().enumerate() {
                let vi = C64::new(1.0, 0.0) / (mu - l);
                one_v = one_v + vi;
                h_v = h_v + vi.scale(hit[i]);
                v_v = v_v + vi * vi;
            }
            let a_out = (one_v * h_v) / v_v;
            let a_con = (h_v * h_v) / v_v;
            let nn = n_str as f64;
            modes.push(ModeDesign {
                id: n * 4 + k as u32,
                sigma: -mu.re,
                omega: mu.im,
                wc: a_con.scale(phi * in_gain / (nn * nn)),
                wo: a_out.scale(eta * in_gain / nn),
            });
        }
        // Horizontal polarisation: weakly excited, weakly coupled, slow.
        if fn_ < 4000.0 {
            let r = 2.0_f64.powf(p.horiz_cents as f64 / 1200.0);
            modes.push(ModeDesign {
                id: n * 4 + 3,
                sigma: sigma_s * (1.0 + 0.15 * nu),
                omega: omega * r,
                wc: C64::default(),
                wo: C64::new(eta * in_gain * (p.horiz_in * p.horiz_out) as f64, 0.0),
            });
        }
    }
    modes
}

impl PianoNote {
    pub fn new(p: NoteParams, sr: f32) -> Self {
        let sr = if sr.is_finite() {
            sr.max(8000.0)
        } else {
            44100.0
        };
        let mut note = Self {
            sr,
            rot_re: Vec::new(),
            rot_im: Vec::new(),
            sub_re: Vec::new(),
            sub_im: Vec::new(),
            z_re: Vec::new(),
            z_im: Vec::new(),
            wc_re: Vec::new(),
            wc_im: Vec::new(),
            wo_re: Vec::new(),
            wo_im: Vec::new(),
            sigma: Vec::new(),
            omega: Vec::new(),
            damp_sigma: Vec::new(),
            id: Vec::new(),
            hammer: None,
            last_peak_force: 0.0,
            last_contact: 0,
            bend: 1.0,
            released: false,
            damper_on: false,
            damper_delay: 0,
            cull_count: 0,
            ref_amp: 0.0,
            amp: 0.0,
            level: 0.0,
            finished: false,
            phantom_a: BiquadResonator::default(),
            cull_scratch: Vec::new(),
            phantom_b: BiquadResonator::default(),
            rng: Rng::new(p.seed ^ 0x7A11),
            thump_left: 0,
            thump_total: 1,
            thump_amp: 0.0,
            thump_lp1: 0.0,
            thump_lp2: 0.0,
            thump_k: 0.0,
            knock_left: 0,
            knock_total: 1,
            knock_amp: 0.0,
            knock_bp: BiquadResonator::default(),
            dnoise_left: 0,
            dnoise_total: 1,
            dnoise_amp: 0.0,
            dnoise_bp: BiquadResonator::default(),
            p,
        };
        let long_q = 6.0;
        let lf = note.p.long_freq;
        note.phantom_a.set_bandpass(lf, long_q, 1.0, sr);
        note.phantom_b
            .set_bandpass((2.0 * lf).min(0.45 * sr), long_q, 0.6, sr);
        note.dnoise_bp.set_bandpass(700.0, 0.8, 1.0, sr);
        note.load_modes(None);
        note.strike();
        note
    }

    /// Re-strike the same key (the string is still vibrating). The new hammer blow acts on
    /// the moving strings; dampers lift again.
    pub fn restrike(&mut self, velocity: f32) {
        self.p.velocity = velocity.clamp(0.0, 1.0);
        self.p.hammer_velocity = super::params::hammer_velocity(self.p.velocity);
        let old: Vec<(u32, f32, f32)> = self
            .id
            .iter()
            .zip(self.z_re.iter().zip(&self.z_im))
            .map(|(&i, (&r, &m))| (i, r, m))
            .collect();
        self.load_modes(Some(&old));
        self.released = false;
        self.damper_on = false;
        self.damper_delay = 0;
        self.finished = false;
        self.strike();
    }

    fn load_modes(&mut self, carry: Option<&[(u32, f32, f32)]>) {
        let modes = design_modes(&self.p);
        let m = modes.len();
        let dt = 1.0 / self.sr as f64;
        let dts = dt / OVERSAMPLE as f64;
        for v in [
            &mut self.rot_re,
            &mut self.rot_im,
            &mut self.sub_re,
            &mut self.sub_im,
            &mut self.z_re,
            &mut self.z_im,
            &mut self.wc_re,
            &mut self.wc_im,
            &mut self.wo_re,
            &mut self.wo_im,
            &mut self.sigma,
            &mut self.omega,
            &mut self.damp_sigma,
        ] {
            v.clear();
            v.reserve(m);
        }
        self.id.clear();
        let max_id = modes.iter().map(|d| d.id).max().unwrap_or(0) as usize;
        let mut index = vec![usize::MAX; max_id + 1];
        for (i, d) in modes.iter().enumerate() {
            index[d.id as usize] = i;
            let r = C64::new(-d.sigma * dt, d.omega * dt * self.bend as f64).exp();
            let s = C64::new(-d.sigma * dts, d.omega * dts * self.bend as f64).exp();
            self.rot_re.push(r.re as f32);
            self.rot_im.push(r.im as f32);
            self.sub_re.push(s.re as f32);
            self.sub_im.push(s.im as f32);
            self.z_re.push(0.0);
            self.z_im.push(0.0);
            self.wc_re.push(d.wc.re as f32);
            self.wc_im.push(d.wc.im as f32);
            self.wo_re.push(d.wo.re as f32);
            self.wo_im.push(d.wo.im as f32);
            self.sigma.push(d.sigma as f32);
            self.omega.push(d.omega as f32);
            self.damp_sigma.push(0.0);
            self.id.push(d.id);
        }
        if let Some(old) = carry {
            for &(id, r, m) in old {
                if let Some(&i) = index.get(id as usize) {
                    if i != usize::MAX {
                        self.z_re[i] = r;
                        self.z_im[i] = m;
                    }
                }
            }
        }
    }

    fn strike(&mut self) {
        self.hammer = Some(Hammer {
            y: self.contact_displacement(),
            v: self.p.hammer_velocity,
            mass: self.p.hammer_mass,
            k: self.p.felt_k,
            p: self.p.felt_p,
            t: 0,
            in_contact: true,
            idle: 0,
            peak_force: 0.0,
            hyst: self.p.felt_hyst,
            prev_dp: 0.0,
        });
        self.ref_amp = 0.0;
        self.cull_count = 0;
        self.last_contact = 0;
        self.last_peak_force = 0.0;
    }

    /// Peak hammer force (N) and contact duration (s) of the last blow.
    pub fn hammer_contact(&self) -> (f32, f32) {
        (self.last_peak_force, self.last_contact as f32 / self.sr)
    }

    pub fn params(&self) -> &NoteParams {
        &self.p
    }

    /// Diagnostics: (frequency Hz, decay rate 1/s, |output weight|, |state|) of every mode.
    pub fn modes(&self) -> Vec<(f32, f32, f32, f32)> {
        (0..self.z_re.len())
            .map(|i| {
                (
                    self.omega[i] / (2.0 * core::f32::consts::PI),
                    self.sigma[i] + self.damp_sigma[i],
                    self.wo_re[i].hypot(self.wo_im[i]),
                    self.z_re[i].hypot(self.z_im[i]),
                )
            })
            .collect()
    }

    pub fn mode_count(&self) -> usize {
        self.z_re.len()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn is_released(&self) -> bool {
        self.released
    }

    /// Smoothed output level estimate.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// Key released: the damper falls onto the strings a few milliseconds later (keys in
    /// the top of the compass have no dampers and ring on).
    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if self.p.damped {
            self.damper_delay = (0.006 * self.sr) as u32 + 1;
        }
    }

    fn engage_damper(&mut self) {
        self.damper_on = true;
        let base = 6.9078 / self.p.damper_t60.max(0.01);
        for i in 0..self.z_re.len() {
            let f = self.omega[i] / (2.0 * core::f32::consts::PI);
            self.damp_sigma[i] = base * (1.0 + f / 1500.0).sqrt();
        }
        self.update_rotations();
        // Felt touching vibrating strings: a short soft buzz.
        self.dnoise_total = (0.05 * self.sr) as u32;
        self.dnoise_left = self.dnoise_total;
        self.dnoise_amp = 0.25 * self.level / OUTPUT_SCALE * self.p.mechanics;
    }

    fn update_rotations(&mut self) {
        let dt = 1.0 / self.sr as f64;
        let dts = dt / OVERSAMPLE as f64;
        let bend = self.bend as f64;
        let has_sub = self.sub_re.len() == self.z_re.len();
        for i in 0..self.z_re.len() {
            let s = (self.sigma[i] + self.damp_sigma[i]) as f64;
            let w = self.omega[i] as f64 * bend;
            let r = C64::new(-s * dt, w * dt).exp();
            self.rot_re[i] = r.re as f32;
            self.rot_im[i] = r.im as f32;
            if has_sub {
                let rs = C64::new(-s * dts, w * dts).exp();
                self.sub_re[i] = rs.re as f32;
                self.sub_im[i] = rs.im as f32;
            }
        }
    }

    #[inline]
    fn contact_displacement(&self) -> f32 {
        let mut acc = 0.0_f32;
        for i in 0..self.z_re.len() {
            acc += self.wc_re[i] * self.z_im[i] + self.wc_im[i] * self.z_re[i];
        }
        acc
    }

    /// Advances one sample at frequency ratio `bend`; returns the bridge force (scaled).
    pub fn tick(&mut self, bend: f32) -> f32 {
        if self.finished {
            return 0.0;
        }
        if (bend - self.bend).abs() > 1e-6 {
            self.bend = bend;
            self.update_rotations();
        }
        if self.damper_delay > 0 {
            self.damper_delay -= 1;
            if self.damper_delay == 0 {
                self.engage_damper();
            }
        }

        let force_out;
        if let Some(mut h) = self.hammer {
            let dts = 1.0 / (self.sr * OVERSAMPLE as f32);
            if h.in_contact {
                for _ in 0..OVERSAMPLE {
                    let delta = (h.y - self.contact_displacement()).clamp(-0.05, 0.05);
                    // Hysteretic felt (Stulov): the force follows the compression *and* its
                    // rate, so it rises faster than it falls.
                    let dp = if delta > 0.0 { delta.powf(h.p) } else { 0.0 };
                    let hyst = h.hyst * (dp - h.prev_dp) / dts;
                    h.prev_dp = dp;
                    let f_raw = if dp > 0.0 {
                        (h.k * (dp + hyst)).max(0.0)
                    } else {
                        0.0
                    };
                    let f = if f_raw.is_finite() {
                        f_raw.min(5000.0)
                    } else {
                        0.0
                    };
                    h.peak_force = h.peak_force.max(f);
                    h.v -= f / h.mass * dts;
                    h.y += h.v * dts;
                    let fd = f * dts;
                    for i in 0..self.z_re.len() {
                        let (zr, zi) = (self.z_re[i], self.z_im[i]);
                        let (sr_, si) = (self.sub_re[i], self.sub_im[i]);
                        self.z_re[i] = sr_ * zr - si * zi + fd;
                        self.z_im[i] = sr_ * zi + si * zr;
                    }
                    if f == 0.0 && h.peak_force > 0.0 {
                        h.idle += 1;
                    } else {
                        h.idle = 0;
                    }
                }
                if h.peak_force > 0.0 {
                    self.last_contact += 1;
                }
                self.last_peak_force = h.peak_force;
                if h.idle >= 8 && h.v < 0.0 {
                    h.in_contact = false;
                    if self.thump_left == 0 {
                        self.start_thump(h.peak_force);
                    }
                }
                force_out = self.bridge_force();
            } else {
                self.advance();
                force_out = self.bridge_force();
                h.y += h.v / self.sr;
                if h.y > self.contact_displacement() {
                    h.in_contact = true;
                    h.idle = 0;
                }
            }
            h.t += 1;
            if !h.in_contact && h.t as f32 > HAMMER_WINDOW * self.sr {
                self.hammer = None;
                self.sub_re.clear();
                self.sub_im.clear();
            } else {
                self.hammer = Some(h);
            }
        } else {
            force_out = self.advance_and_output();
            self.cull_count += 1;
            if self.cull_count >= CULL_INTERVAL {
                self.cull_count = 0;
                self.cull();
            }
        }

        // Phantom partials: longitudinal motion driven by the string's stretching.
        let mut y = force_out;
        if self.p.phantom_gain > 0.0 {
            let sq = force_out * force_out * self.p.phantom_gain;
            y += self.phantom_a.process(sq) + self.phantom_b.process(sq);
        }
        y += self.mechanical_noise();

        let out = y * OUTPUT_SCALE;
        let a = out.abs();
        self.level = if a > self.level {
            a
        } else {
            self.level * (1.0 - 8.0 / self.sr) + a * (8.0 / self.sr)
        };
        out
    }

    #[inline]
    fn advance(&mut self) {
        for i in 0..self.z_re.len() {
            let (zr, zi) = (self.z_re[i], self.z_im[i]);
            let (rr, ri) = (self.rot_re[i], self.rot_im[i]);
            self.z_re[i] = rr * zr - ri * zi;
            self.z_im[i] = rr * zi + ri * zr;
        }
    }

    #[inline]
    fn bridge_force(&self) -> f32 {
        let mut acc = 0.0_f32;
        for i in 0..self.z_re.len() {
            acc += self.wo_re[i] * self.z_im[i] + self.wo_im[i] * self.z_re[i];
        }
        acc
    }

    /// Fused mode update and output, vectorisation-friendly (8 lanes).
    #[inline]
    fn advance_and_output(&mut self) -> f32 {
        let n = self.z_re.len();
        let mut acc = [0.0_f32; 8];
        let chunks = n / 8;
        for c in 0..chunks {
            let o = c * 8;
            let zr = &mut self.z_re[o..o + 8];
            let zi = &mut self.z_im[o..o + 8];
            let rr = &self.rot_re[o..o + 8];
            let ri = &self.rot_im[o..o + 8];
            let wr = &self.wo_re[o..o + 8];
            let wi = &self.wo_im[o..o + 8];
            for k in 0..8 {
                let a = rr[k] * zr[k] - ri[k] * zi[k];
                let b = rr[k] * zi[k] + ri[k] * zr[k];
                zr[k] = a;
                zi[k] = b;
                acc[k] += wr[k] * b + wi[k] * a;
            }
        }
        let mut sum: f32 = acc.iter().sum();
        for i in chunks * 8..n {
            let (zr, zi) = (self.z_re[i], self.z_im[i]);
            let a = self.rot_re[i] * zr - self.rot_im[i] * zi;
            let b = self.rot_re[i] * zi + self.rot_im[i] * zr;
            self.z_re[i] = a;
            self.z_im[i] = b;
            sum += self.wo_re[i] * b + self.wo_im[i] * a;
        }
        sum
    }

    fn cull(&mut self) {
        let mut total = 0.0_f32;
        let mut amps = core::mem::take(&mut self.cull_scratch);
        amps.clear();
        for i in 0..self.z_re.len() {
            let z = (self.z_re[i] * self.z_re[i] + self.z_im[i] * self.z_im[i]).sqrt();
            let w = (self.wo_re[i] * self.wo_re[i] + self.wo_im[i] * self.wo_im[i]).sqrt();
            let a = z * w;
            total += a;
            amps.push(a);
        }
        if self.ref_amp == 0.0 {
            self.ref_amp = total.max(1e-12);
        }
        self.amp = total;
        let floor = self.ref_amp * CULL_REL;
        let mut i = 0;
        while i < self.z_re.len() {
            if !amps[i].is_finite() || amps[i] < floor {
                let last = self.z_re.len() - 1;
                amps.swap(i, last);
                for v in [
                    &mut self.rot_re,
                    &mut self.rot_im,
                    &mut self.z_re,
                    &mut self.z_im,
                    &mut self.wc_re,
                    &mut self.wc_im,
                    &mut self.wo_re,
                    &mut self.wo_im,
                    &mut self.sigma,
                    &mut self.omega,
                    &mut self.damp_sigma,
                ] {
                    v.swap_remove(i);
                }
                self.id.swap_remove(i);
                amps.pop();
            } else {
                i += 1;
            }
        }
        self.cull_scratch = amps;
        let scaled = total * OUTPUT_SCALE;
        if (!total.is_finite() || total < self.ref_amp * END_REL || scaled < END_ABS)
            && self.thump_left == 0
            && self.knock_left == 0
            && self.dnoise_left == 0
        {
            self.finished = true;
        }
    }

    fn start_thump(&mut self, peak_force: f32) {
        // The action's own sounds, scaled to the string sound they accompany: the key
        // bottoming on the keybed (a dull wooden thud, strongest in the treble where the
        // strings are weakest) and the hammer's impact on the strings (a short, bright knock
        // that the soundboard radiates directly).
        let kb = self.p.note as f32;
        let _ = peak_force;
        // Scaled by the hammer's momentum, which drives both the key and the impact.
        let momentum = self.p.hammer_mass * self.p.hammer_velocity;
        let lvl = momentum * action_noise_scale(kb) * self.p.mechanics;
        let v = self.p.velocity;
        let treble = ((kb - 48.0) / 48.0).clamp(0.0, 1.0);
        self.thump_total = (0.016 * self.sr) as u32;
        self.thump_left = self.thump_total;
        self.thump_amp = lvl * (0.8 + 0.4 * v) * body_knock_gain(kb);
        let fc = 220.0 + 700.0 * v;
        self.thump_k = 1.0 - (-2.0 * core::f32::consts::PI * fc / self.sr).exp();
        self.knock_total = (0.004 * self.sr) as u32;
        self.knock_left = self.knock_total;
        self.knock_amp = lvl * (0.5 + 0.35 * treble) * (0.6 + 0.6 * v);
        let kf = (1400.0 + 2600.0 * v).min(0.4 * self.sr);
        self.knock_bp.set_bandpass(kf, 0.8, 1.0, self.sr);
    }

    fn mechanical_noise(&mut self) -> f32 {
        let mut y = 0.0;
        if self.thump_left > 0 {
            let ph = 1.0 - self.thump_left as f32 / self.thump_total as f32;
            let env = (core::f32::consts::PI * ph).sin() * (1.0 - ph);
            let x = self.rng.next_f32_bipolar();
            self.thump_lp1 += self.thump_k * (x - self.thump_lp1);
            self.thump_lp2 += self.thump_k * (self.thump_lp1 - self.thump_lp2);
            y += self.thump_lp2 * env * self.thump_amp;
            self.thump_left -= 1;
        }
        if self.knock_left > 0 {
            let ph = 1.0 - self.knock_left as f32 / self.knock_total as f32;
            let env = (1.0 - ph) * (1.0 - ph);
            let x = self.rng.next_f32_bipolar();
            y += self.knock_bp.process(x) * env * self.knock_amp;
            self.knock_left -= 1;
        }
        if self.dnoise_left > 0 {
            let ph = 1.0 - self.dnoise_left as f32 / self.dnoise_total as f32;
            let env = (1.0 - ph) * (1.0 - ph);
            let x = self.rng.next_f32_bipolar();
            y += self.dnoise_bp.process(x) * env * self.dnoise_amp * 0.1;
            self.dnoise_left -= 1;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coupled_unison_eigenvalues() {
        let w = 2.0 * core::f64::consts::PI * 2100.0;
        for &det in &[0.0_f64, 0.3, 3.0] {
            let lam: Vec<C64> = [-1.0, 0.0, 1.0]
                .iter()
                .map(|&k| C64::new(-2.9, w * (1.0 + k * det * 5.8e-4) + 0.01 * k))
                .collect();
            let c = C64::new(-1.5, 0.2);
            let (eig_arr, eig_len) = coupled_eigen(&lam, c);
            let eig = &eig_arr[..eig_len];
            let tr_l = lam.iter().fold(C64::default(), |a, &b| a + b) + c.scale(3.0);
            let tr_e = eig.iter().fold(C64::default(), |a, &b| a + b);
            assert!((tr_l - tr_e).abs() < 1e-6, "{tr_l:?} vs {tr_e:?}");
            for e in eig {
                // Secular equation 1 = c Σ 1/(μ − λ_i)
                let s = lam
                    .iter()
                    .fold(C64::default(), |a, &l| a + C64::new(1.0, 0.0) / (*e - l));
                let r = C64::new(1.0, 0.0) - c * s;
                assert!(r.abs() < 1e-6, "residual {r:?} for {e:?}");
            }
            // Decays lie between the bare string and string + full coupling.
            for e in eig {
                assert!(-e.re > 2.9 - 1e-6 && -e.re < 2.9 + 4.5 + 1e-6, "{e:?}");
            }
        }
    }
}
