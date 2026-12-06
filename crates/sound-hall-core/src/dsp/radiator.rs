//! Vibrating, radiating structures: soundboards and instrument bodies.
//!
//! A wooden body or soundboard is a plate (or shell) with hundreds of vibration modes. Below
//! a few hundred hertz there are only a handful of them (the "body resonances"), but above
//! that they crowd together, overlap and give real instruments their irregular, slightly
//! reverberant, "woody" response, which filters and a few resonators cannot imitate. Here
//! the whole modal field is synthesised from its statistics:
//!
//! * mode density (one mode per `spacing` Hz on average, the frequencies scattered),
//! * a loss factor `η(f)` for each mode's decay (`σ = π η f`),
//! * the average response (`target`), which each mode's amplitude follows through
//!   `√(σ / density)` so the *expected* power response is exactly `target²`,
//! * how each mode is excited at the drive point and picked up at two microphones
//!   (independent random mode-shape values, correlated in the bass where the modes are
//!   large and slow, independent in the treble).
//!
//! The result is a stereo impulse response per drive region, applied by FFT convolution.
//! The piano soundboard and the string-instrument bodies both come from here.

use std::sync::{Arc, Mutex};

use super::math::Rng;

/// One family of modes.
#[derive(Clone, Copy, Debug)]
pub struct ModeLayer {
    /// Average spacing between neighbouring modes (Hz).
    pub spacing: f32,
    /// Multiplier on the loss factor.
    pub eta_scale: f32,
    /// Relative amplitude.
    pub weight: f32,
}

/// Statistical description of a radiating structure.
#[derive(Clone, Debug)]
pub struct RadiatorSpec {
    /// Cache key: two specs with the same id must be identical.
    pub id: String,
    pub layers: Vec<ModeLayer>,
    /// Loss factor `η(f) = eta[0] + eta[1]·(100/f)^0.7 + eta[2]·f/1000`.
    pub eta: [f32; 3],
    /// Lowest mode frequency (Hz).
    pub f_min: f32,
    /// Average magnitude response.
    pub target: fn(f32) -> f32,
    /// Response length (s).
    pub seconds: f32,
    /// Microphone correlation `rho_floor + rho_lift / (1 + (f/rho_corner)²)`.
    pub rho_floor: f32,
    pub rho_lift: f32,
    pub rho_corner: f32,
    /// Number of drive regions (bridge points).
    pub regions: usize,
    /// Spectral tilt between the first and last region (exponent of `f/1 kHz`).
    pub region_tilt: f32,
    /// Level difference between the microphones across regions (±fraction at the ends).
    pub region_spread: f32,
    /// Arrival difference between the microphones at the end regions (s).
    pub region_lag: f32,
    /// Seed of the mode frequencies and losses (the structure itself).
    pub seed: u64,
    /// Seed of the mode shapes at the drive points (region `r` uses `+ r·7919`).
    pub region_seed: u64,
}

/// Stereo impulse responses, one `(left, right)` pair per region, each normalised to unit
/// average energy per channel (before the placement gains).
pub type RadiatorIrs = Arc<Vec<(Vec<f32>, Vec<f32>)>>;

/// Computes (or returns the cached) responses for `spec` at `sr`.
pub fn radiator_irs(spec: &RadiatorSpec, sr: f32) -> RadiatorIrs {
    type Cache = Vec<(String, u32, RadiatorIrs)>;
    static CACHE: Mutex<Cache> = Mutex::new(Vec::new());
    let key = sr.to_bits();
    if let Ok(c) = CACHE.lock() {
        if let Some((_, _, v)) = c.iter().find(|(id, k, _)| *k == key && *id == spec.id) {
            return Arc::clone(v);
        }
    }
    let v = Arc::new(compute(spec, sr));
    if let Ok(mut c) = CACHE.lock() {
        if c.len() >= 24 {
            c.remove(0);
        }
        c.push((spec.id.clone(), key, Arc::clone(&v)));
    }
    v
}

struct Mode {
    f: f32,
    sigma: f32,
    amp: f32,
    phase: f32,
}

fn compute(spec: &RadiatorSpec, sr: f32) -> Vec<(Vec<f32>, Vec<f32>)> {
    let len = ((spec.seconds * sr) as usize).max(64);
    let mut rng = Rng::new(spec.seed);
    let fmax = 0.45 * sr;
    let mut modes = Vec::new();
    for layer in &spec.layers {
        let density = 1.0 / layer.spacing;
        let mut f = spec.f_min + layer.spacing * rng.next_f32_unipolar();
        while f < fmax {
            let [e0, e1, e2] = spec.eta;
            let eta = layer.eta_scale * (e0 + e1 * (100.0 / f).powf(0.7) + e2 * f / 1000.0);
            let sigma = core::f32::consts::PI * eta * f;
            modes.push(Mode {
                f,
                sigma,
                amp: (spec.target)(f) * (sigma / density).sqrt() * layer.weight,
                phase: 0.6 * rng.next_f32_bipolar(),
            });
            f += layer.spacing * (0.4 + 1.2 * rng.next_f32_unipolar());
        }
    }

    let fade_start = len * 3 / 4;
    let regions = spec.regions.max(1);
    let mut out = Vec::with_capacity(regions);
    for region in 0..regions {
        let pos = if regions > 1 {
            2.0 * region as f32 / (regions - 1) as f32 - 1.0
        } else {
            0.0
        };
        let mut rng = Rng::new(spec.region_seed.wrapping_add(region as u64 * 7919));
        let mut ir_l = vec![0.0_f64; len];
        let mut ir_r = vec![0.0_f64; len];
        for m in &modes {
            // Mode shape at the drive point and at the two microphones. Amplitudes scatter
            // less than a Gaussian would: a real structure's mobility swings by roughly
            // ±10 dB, not into the bottomless notches of a random field.
            let g1 = (0.65 + 0.7 * rng.next_f32_unipolar()) * rng.next_f32_bipolar().signum();
            let g2 = (0.65 + 0.7 * rng.next_f32_unipolar()) * rng.next_f32_bipolar().signum();
            let tilt = (m.f / 1000.0).powf(0.5 * spec.region_tilt * pos);
            let rho = spec.rho_floor + spec.rho_lift / (1.0 + (m.f / spec.rho_corner).powi(2));
            let a = m.amp * tilt;
            let al = (a * g1) as f64;
            let ar = (a * (rho * g1 + (1.0 - rho * rho).max(0.0).sqrt() * g2)) as f64;
            let n = ((9.0 / m.sigma * sr) as usize).min(len);
            let w = 2.0 * core::f64::consts::PI * m.f as f64 / sr as f64;
            let decay = (-(m.sigma as f64) / sr as f64).exp();
            let (rot_re, rot_im) = (decay * w.cos(), decay * w.sin());
            let (mut zr, mut zi) = ((m.phase as f64).cos(), (m.phase as f64).sin());
            for i in 0..n {
                ir_l[i] += al * zr;
                ir_r[i] += ar * zr;
                let t = zr * rot_re - zi * rot_im;
                zi = zr * rot_im + zi * rot_re;
                zr = t;
            }
        }
        for i in fade_start..len {
            let t = (i - fade_start) as f64 / (len - fade_start) as f64;
            let g = 0.5 * (1.0 + (core::f64::consts::PI * t).cos());
            ir_l[i] *= g;
            ir_r[i] *= g;
        }
        let norm = |v: &[f64]| (v.iter().map(|x| x * x).sum::<f64>()).sqrt().max(1e-12);
        let k = 2.0 / (norm(&ir_l) + norm(&ir_r));
        // Placement: the nearer microphone hears this region a little earlier and louder.
        let gain_l = (1.0 - spec.region_spread * pos) as f64 * k;
        let gain_r = (1.0 + spec.region_spread * pos) as f64 * k;
        let lag = (spec.region_lag * sr * pos.abs()) as usize;
        let (lag_l, lag_r) = if pos > 0.0 { (lag, 0) } else { (0, lag) };
        let shift = |v: &[f64], lag: usize, g: f64| -> Vec<f32> {
            (0..len)
                .map(|i| {
                    if i >= lag {
                        (v[i - lag] * g) as f32
                    } else {
                        0.0
                    }
                })
                .collect()
        };
        out.push((shift(&ir_l, lag_l, gain_l), shift(&ir_r, lag_r, gain_r)));
    }
    out
}

/// Instrument families whose wooden (or skin) body is modelled as a radiator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyKind {
    /// Violin family; the parameter is the preset's body frequency scale (1 = violin).
    Bowed(f32),
    /// Flat-top guitar-like box; parameter: size (1 = classical guitar, larger = bigger).
    Guitar(f32),
    /// Long soundboard (harp, harpsichord, koto, dulcimer); parameter: size.
    Board(f32),
    /// Skin or gourd resonator (banjo, shamisen, sitar).
    Skin,
}

fn body_target(f: f32) -> f32 {
    // Flat on average above the lowest (separately modelled) body resonances, fading in
    // smoothly below, with the gentle treble roll-off of a wooden radiator.
    let x = (f / 350.0).powi(2);
    (x / (1.0 + x)).sqrt() / (1.0 + (f / 9000.0).powi(2)).sqrt()
}

impl BodyKind {
    /// The statistical description of this body.
    pub fn spec(self) -> RadiatorSpec {
        let q = |x: f32| (x * 100.0).round() as i32;
        let (id, spacing, eta, seconds, seed) = match self {
            // Violin-family bodies: modal spacing scales with plate area.
            BodyKind::Bowed(s) => {
                let s = s.clamp(0.15, 1.5);
                (
                    format!("bowed{}", q(s)),
                    32.0 * s,
                    [0.018, 0.02, 0.006],
                    0.3,
                    0x7105,
                )
            }
            BodyKind::Guitar(s) => (
                format!("guitar{}", q(s)),
                24.0 / s.max(0.3),
                [0.015, 0.02, 0.005],
                0.35,
                0x6017,
            ),
            BodyKind::Board(s) => (
                format!("board{}", q(s)),
                16.0 / s.max(0.3),
                [0.02, 0.02, 0.006],
                0.4,
                0xB0A2,
            ),
            BodyKind::Skin => ("skin".to_string(), 45.0, [0.07, 0.03, 0.01], 0.25, 0x5C17),
        };
        RadiatorSpec {
            id,
            layers: vec![
                ModeLayer {
                    spacing,
                    eta_scale: 1.0,
                    weight: 1.0,
                },
                // Strongly damped, overlapping modes: the direct, smooth part of the
                // radiation that keeps notes from falling into deep notches.
                ModeLayer {
                    spacing: spacing * 0.5,
                    eta_scale: 8.0,
                    weight: 0.7,
                },
            ],
            eta,
            f_min: 120.0,
            target: body_target,
            seconds,
            rho_floor: 0.25,
            rho_lift: 0.6,
            rho_corner: 400.0,
            regions: 1,
            region_tilt: 0.0,
            region_spread: 0.0,
            region_lag: 0.0,
            seed,
            region_seed: seed ^ 0x0B0A_2D00,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_finite_and_normalised() {
        for kind in [
            BodyKind::Bowed(1.0),
            BodyKind::Bowed(0.22),
            BodyKind::Guitar(1.0),
            BodyKind::Board(1.0),
            BodyKind::Skin,
        ] {
            let irs = radiator_irs(&kind.spec(), 44100.0);
            let (l, r) = &irs[0];
            assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()));
            let e: f32 =
                l.iter().map(|x| x * x).sum::<f32>() + r.iter().map(|x| x * x).sum::<f32>();
            assert!((e / 2.0 - 1.0).abs() < 0.3, "{kind:?} energy {e}");
        }
    }
}
