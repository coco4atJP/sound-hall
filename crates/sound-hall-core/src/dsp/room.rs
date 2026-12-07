//! Physically based room acoustics.
//!
//! [`room_ir`] computes the impulse responses of a real-sized hall between sound sources
//! on its stage and a stereo microphone pair in the audience, the way acoustics software
//! does, instead of building a reverb out of feedback delay lines:
//!
//! * **Early reflections** come from the image-source method in a shoebox room. Each wall
//!   bounce loses energy and treble (one absorption filter per bounce), arrives at the two
//!   microphones at slightly different times and levels (spaced, angled cardioids), and is
//!   partly scattered by the surface into a short diffuse burst rather than a perfect click.
//! * **The late reverberation** is a stochastic, statistically exact diffuse field: noise
//!   whose level follows the room's energy density `4πc/V` and decays per octave band with
//!   that band's reverberation time (walls and air absorb treble faster), while the two
//!   microphone signals keep the frequency-dependent coherence of a real diffuse field
//!   (correlated in the bass, independent in the treble).
//!
//! The two parts are cross-faded around the room's mixing time `≈ √V` ms, so the echo
//! density grows from discrete reflections into a smooth tail as it does in a real hall.

use std::sync::{Arc, Mutex};

use super::math::Rng;

const C: f64 = 343.0;

/// Geometry and absorption of a hall.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomSpec {
    /// Room dimensions (m): width, depth, height.
    pub dims: [f64; 3],
    /// Two sound sources on the stage (left and right halves of the instrument or band).
    pub sources: [[f64; 3]; 2],
    /// Centre of the microphone pair.
    pub mic_centre: [f64; 3],
    /// Distance between the two capsules (m).
    pub mic_spacing: f64,
    /// Angle of each capsule away from the source direction (rad).
    pub mic_half_angle: f64,
    /// Reverberation time per octave band: (centre Hz, seconds).
    pub rt60: Vec<(f64, f64)>,
    /// Corner frequency of the treble loss at each wall bounce (Hz).
    pub wall_corner: f64,
    /// Fraction of reflected energy scattered diffusely by the surfaces.
    pub scattering: f64,
}

impl RoomSpec {
    /// A medium concert hall. `size` (0–1) scales the room and its reverberation time;
    /// `damp` (0–1) makes the treble die away faster.
    pub fn concert_hall(size: f32, damp: f32) -> Self {
        let size = size.clamp(0.0, 1.0) as f64;
        let damp = damp.clamp(0.0, 1.0) as f64;
        let s = 0.55 + 0.6 * size;
        let dims = [32.0 * s, 24.0 * s, 13.0 * s.sqrt()];
        // Mid-band reverberation of a concert hall, 1.2 s (small) .. 2.6 s (large).
        let rt_mid = 0.9 + 1.7 * size;
        let tilt = 0.25 + 0.75 * damp;
        let rt60 = [
            (63.0, 1.30),
            (125.0, 1.22),
            (250.0, 1.10),
            (500.0, 1.03),
            (1000.0, 1.0),
            (2000.0, 1.0 - 0.18 * tilt),
            (4000.0, 1.0 - 0.38 * tilt),
            (8000.0, 1.0 - 0.62 * tilt),
            (16000.0, 1.0 - 0.80 * tilt),
        ]
        .iter()
        .map(|&(f, k)| (f, rt_mid * k))
        .collect();
        let stage_y = 4.0 * s;
        Self {
            dims,
            sources: [
                [dims[0] * 0.5 - 1.4, stage_y, 1.2],
                [dims[0] * 0.5 + 1.4, stage_y + 0.6, 1.2],
            ],
            mic_centre: [dims[0] * 0.5 + 0.3, stage_y + 7.5 * s, 3.2],
            mic_spacing: 0.3,
            mic_half_angle: 50f64.to_radians(),
            rt60,
            wall_corner: 9000.0 - 5000.0 * damp,
            scattering: 0.35,
        }
    }

    fn rt_at(&self, f: f64) -> f64 {
        let r = &self.rt60;
        if r.is_empty() {
            return 1.0;
        }
        if f <= r[0].0 {
            return r[0].1.max(0.05);
        }
        for w in r.windows(2) {
            if f <= w[1].0 {
                let denom = (w[1].0 / w[0].0.max(1e-6)).ln();
                let t = if denom.abs() > 1e-12 {
                    ((f / w[0].0.max(1e-6)).ln() / denom).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                return (w[0].1 + t * (w[1].1 - w[0].1)).max(0.05);
            }
        }
        r[r.len() - 1].1.max(0.05)
    }

    fn volume(&self) -> f64 {
        self.dims[0] * self.dims[1] * self.dims[2]
    }

    /// Mixing time (s): after this the reflections have merged into a diffuse field.
    fn mixing_time(&self) -> f64 {
        0.001 * self.volume().sqrt()
    }

    fn mean_reflection(&self) -> f64 {
        // Sabine: A = 0.161 V / T, mean absorption = A / S; pressure reflection √(1 − α).
        let [x, y, z] = self.dims;
        let area = 2.0 * (x * y + x * z + y * z);
        let alpha = (0.161 * self.volume() / (self.rt_at(500.0) * area)).clamp(0.02, 0.95);
        (1.0 - alpha).sqrt()
    }
}

/// Impulse responses from each source to each microphone, relative to the direct sound
/// (which is not included: the dry signal plays that part). `[source][mic]`.
pub struct RoomIr {
    pub ir: [[Vec<f32>; 2]; 2],
}

/// Cached computation: a room takes a moment to compute, and every engine instance at the
/// same sample rate shares it.
pub fn room_ir(spec: &RoomSpec, sr: f32) -> Arc<RoomIr> {
    type Cache = Vec<(RoomSpec, u32, Arc<RoomIr>)>;
    static CACHE: Mutex<Cache> = Mutex::new(Vec::new());
    let key = sr.to_bits();
    if let Ok(cache) = CACHE.lock() {
        if let Some((_, _, ir)) = cache.iter().find(|(s, k, _)| *k == key && s == spec) {
            return Arc::clone(ir);
        }
    }
    let ir = Arc::new(compute(spec, sr as f64));
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((spec.clone(), key, Arc::clone(&ir)));
    }
    ir
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn norm(a: [f64; 3]) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn gauss(rng: &mut Rng) -> f64 {
    let s: f64 = (0..4).map(|_| rng.next_f32_unipolar() as f64).sum();
    (s - 2.0) * 3f64.sqrt()
}

/// Cardioid pickup with a little leakage, as real capsules have.
fn cardioid(axis: [f64; 3], dir: [f64; 3]) -> f64 {
    let denom = norm(axis) * norm(dir);
    if denom <= 1e-12 {
        return 1.0;
    }
    let c = ((axis[0] * dir[0] + axis[1] * dir[1] + axis[2] * dir[2]) / denom).clamp(-1.0, 1.0);
    0.08 + 0.92 * 0.5 * (1.0 + c)
}

/// Biquad (direct form I) for offline filtering.
#[derive(Clone, Copy)]
struct Bq {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Bq {
    fn bandpass(f: f64, q: f64, sr: f64) -> Self {
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b: [alpha / a0, 0.0, -alpha / a0],
            a: [-2.0 * w.cos() / a0, (1.0 - alpha) / a0],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn highpass(f: f64, q: f64, sr: f64) -> Self {
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let alpha = w.sin() / (2.0 * q);
        let cw = w.cos();
        let a0 = 1.0 + alpha;
        Self {
            b: [
                (1.0 + cw) / 2.0 / a0,
                -(1.0 + cw) / a0,
                (1.0 + cw) / 2.0 / a0,
            ],
            a: [-2.0 * cw / a0, (1.0 - alpha) / a0],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }

    fn power_at(&self, f: f64, sr: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let nr = self.b[0] + self.b[1] * c1 + self.b[2] * c2;
        let ni = -self.b[1] * s1 - self.b[2] * s2;
        let dr = 1.0 + self.a[0] * c1 + self.a[1] * c2;
        let di = -self.a[0] * s1 - self.a[1] * s2;
        (nr * nr + ni * ni) / (dr * dr + di * di)
    }
}

/// Adds a band-limited impulse (8-tap windowed sinc) at fractional position `t`.
fn add_impulse(buf: &mut [f64], t: f64, amp: f64) {
    let i0 = t.floor() as isize;
    let frac = t - i0 as f64;
    for k in -3..=4isize {
        let idx = i0 + k;
        if idx < 0 || idx as usize >= buf.len() {
            continue;
        }
        let x = k as f64 - frac;
        let sinc = if x.abs() < 1e-9 {
            1.0
        } else {
            (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
        };
        let win = 0.5 + 0.5 * (std::f64::consts::PI * x / 4.5).cos();
        buf[idx as usize] += amp * sinc * win;
    }
}

fn compute(spec: &RoomSpec, sr: f64) -> RoomIr {
    let rt_max = spec.rt60.iter().map(|r| r.1).fold(0.0, f64::max);
    let len = ((rt_max * 1.05).min(4.5) * sr) as usize;
    let t_mix = spec.mixing_time();
    let t_early = 1.6 * t_mix;
    let beta = spec.mean_reflection();
    let mut rng = Rng::new(0x0AC0_0571);

    // Microphone capsules: spaced across the hall's width, each turned away from the
    // stage centre by the half angle.
    let stage = [
        0.5 * (spec.sources[0][0] + spec.sources[1][0]),
        0.5 * (spec.sources[0][1] + spec.sources[1][1]),
        spec.sources[0][2],
    ];
    let to_stage = sub(stage, spec.mic_centre);
    let ang = to_stage[1].atan2(to_stage[0]);
    let mics: Vec<([f64; 3], [f64; 3])> = [-1.0f64, 1.0]
        .iter()
        .map(|&side| {
            // side −1 = left microphone (smaller x when facing the stage along −y).
            let pos = [
                spec.mic_centre[0] - side * 0.5 * spec.mic_spacing,
                spec.mic_centre[1],
                spec.mic_centre[2],
            ];
            let a = ang + side * spec.mic_half_angle;
            let axis = [a.cos(), a.sin(), to_stage[2] / norm(to_stage)];
            (pos, axis)
        })
        .collect();

    // Reference: direct-sound distance (the IR is expressed relative to it).
    let r_ref = norm(to_stage);
    let t_ref = r_ref / C;

    let mut out: [[Vec<f64>; 2]; 2] = Default::default();
    for (si, src) in spec.sources.iter().enumerate() {
        // Early reflections, sorted by number of bounces so each order gets its own
        // cumulative wall filtering.
        const MAX_ORDER: usize = 14;
        let mut by_order = vec![vec![vec![0.0_f64; len]; 2]; MAX_ORDER + 1];
        let reach = C * (t_early + t_ref);
        let kx = (reach / (2.0 * spec.dims[0])).ceil() as i32 + 1;
        let ky = (reach / (2.0 * spec.dims[1])).ceil() as i32 + 1;
        let kz = (reach / (2.0 * spec.dims[2])).ceil() as i32 + 1;
        for nx in -kx..=kx {
            for ny in -ky..=ky {
                for nz in -kz..=kz {
                    for u in 0..8u32 {
                        let (ux, uy, uz) = ((u & 1) as i32, ((u >> 1) & 1) as i32, (u >> 2) as i32);
                        let hits = (2 * nx - ux).unsigned_abs()
                            + (2 * ny - uy).unsigned_abs()
                            + (2 * nz - uz).unsigned_abs();
                        if hits == 0 {
                            continue; // the direct sound
                        }
                        let img = [
                            (1 - 2 * ux) as f64 * src[0] + 2.0 * nx as f64 * spec.dims[0],
                            (1 - 2 * uy) as f64 * src[1] + 2.0 * ny as f64 * spec.dims[1],
                            (1 - 2 * uz) as f64 * src[2] + 2.0 * nz as f64 * spec.dims[2],
                        ];
                        let order = (hits as usize).min(MAX_ORDER);
                        for (mi, (pos, axis)) in mics.iter().enumerate() {
                            let d = sub(img, *pos);
                            let r = norm(d);
                            if r <= 1e-6 {
                                continue;
                            }
                            let t = r / C - t_ref;
                            if !(0.0..t_early).contains(&t) {
                                continue;
                            }
                            // Fade the discrete reflections out across the mixing time.
                            let mix_span = (t_early - t_mix).max(1e-6);
                            let x = ((t - t_mix) / mix_span).clamp(0.0, 1.0);
                            let w_early = (0.5 * std::f64::consts::PI * x).cos();
                            let amp =
                                beta.powi(hits as i32) * cardioid(*axis, d) * r_ref / r * w_early;
                            let buf = &mut by_order[order][mi];
                            let spec_amp = amp * (1.0 - spec.scattering).sqrt();
                            add_impulse(buf, t * sr, spec_amp);
                            // Diffusely scattered part: a short burst spread in time.
                            let tau = (0.0008 + 0.0004 * hits as f64) * sr;
                            let n = (4.0 * tau) as usize;
                            let start = (t * sr) as usize;
                            let g = amp * (spec.scattering * 2.0 / tau).sqrt();
                            for k in 0..n {
                                if let Some(v) = buf.get_mut(start + k) {
                                    *v += g * gauss(&mut rng) * (-(k as f64) / tau).exp();
                                }
                            }
                        }
                    }
                }
            }
        }
        // Wall absorption: one gentle low-pass per bounce.
        let pole = (-2.0 * std::f64::consts::PI * spec.wall_corner / sr).exp();
        for (order, chans) in by_order.iter_mut().enumerate() {
            for ch in chans.iter_mut() {
                for _ in 0..order {
                    let mut z = 0.0;
                    for v in ch.iter_mut() {
                        z = *v + pole * (z - *v);
                        *v = z;
                    }
                }
            }
        }
        for chans in &by_order {
            for mi in 0..2 {
                if out[si][mi].is_empty() {
                    out[si][mi] = vec![0.0; len];
                }
                for (o, v) in out[si][mi].iter_mut().zip(&chans[mi]) {
                    *o += v;
                }
            }
        }

        // Late diffuse field, band by band.
        let first = {
            // Earliest reflection: floor bounce to the nearest capsule.
            let img = [src[0], src[1], -src[2]];
            mics.iter()
                .map(|(p, _)| norm(sub(img, *p)) / C - t_ref)
                .fold(f64::MAX, f64::min)
                .max(0.0)
        };
        // Energy density of a diffuse field per unit emitted energy, as seen by a cardioid
        // (a third of an omni's diffuse-field energy), relative to the direct sound at r_ref.
        let level = (4.0 * std::f64::consts::PI * C / (spec.volume() * sr) / 3.0).sqrt() * r_ref;
        let centres: Vec<f64> = [
            63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
        ]
        .into_iter()
        .filter(|&f| f < 0.45 * sr)
        .collect();
        let q = std::f64::consts::SQRT_2;
        // Normalise the band set to a flat total power response.
        let mut probe = 0.0;
        let mut count = 0.0;
        let mut f = 100.0;
        while f < 0.4 * sr && f < 12000.0 {
            probe += centres
                .iter()
                .map(|&c| Bq::bandpass(c, q, sr).power_at(f, sr))
                .sum::<f64>();
            count += 1.0;
            f *= 1.12;
        }
        let band_norm = if probe > 1e-12 {
            (count / probe).sqrt()
        } else {
            1.0
        };
        let ramp_span = (t_early - first).max(1e-6);
        let noise: [Vec<f64>; 2] =
            core::array::from_fn(|_| (0..len).map(|_| gauss(&mut rng)).collect());
        for &fc in &centres {
            let rt = spec.rt_at(fc);
            // Diffuse-field coherence of the capsule pair at this frequency.
            let k = 2.0 * std::f64::consts::PI * fc / C * spec.mic_spacing;
            let sinc = if k.abs() < 1e-9 { 1.0 } else { k.sin() / k };
            let coh = (0.75 * sinc).clamp(0.0, 0.75);
            let mut bp: [Bq; 2] = [Bq::bandpass(fc, q, sr); 2];
            let decay = -6.907_755 / (rt * sr);
            for i in 0..len {
                let t = i as f64 / sr;
                let a = bp[0].process(noise[0][i]) * band_norm;
                let b = bp[1].process(noise[1][i]) * band_norm;
                let ramp = ((t - first) / ramp_span).clamp(0.0, 1.0);
                let w = (0.5 * std::f64::consts::PI * ramp).sin();
                let env = level * w * ((i as f64 + t_ref * sr) * decay).exp();
                out[si][0][i] += env * a;
                out[si][1][i] += env * (coh * a + (1.0 - coh * coh).sqrt() * b);
            }
        }
    }

    // Gentle rumble filter and a fade over the last 10 %.
    let fade_start = len * 9 / 10;
    let ir = out.map(|chans| {
        chans.map(|mut v| {
            let mut hp = Bq::highpass(40.0, 0.7, sr);
            for x in v.iter_mut() {
                *x = hp.process(*x);
            }
            for (i, x) in v.iter_mut().enumerate().skip(fade_start) {
                let u = (i - fade_start) as f64 / (len - fade_start) as f64;
                *x *= 0.5 * (1.0 + (std::f64::consts::PI * u).cos());
            }
            v.into_iter().map(|x| x as f32).collect::<Vec<f32>>()
        })
    });
    RoomIr { ir }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band_rt(ir: &[f32], sr: f64, fc: f64) -> f64 {
        // Schroeder backward integration of the band-filtered response, T20 fit.
        let mut bp = Bq::bandpass(fc, std::f64::consts::SQRT_2, sr);
        let e: Vec<f64> = ir.iter().map(|&x| bp.process(x as f64).powi(2)).collect();
        let mut sch = vec![0.0; e.len()];
        let mut acc = 0.0;
        for i in (0..e.len()).rev() {
            acc += e[i];
            sch[i] = acc;
        }
        let db = |i: usize| 10.0 * (sch[i] / sch[0]).log10();
        let i5 = (0..e.len()).find(|&i| db(i) < -5.0).unwrap();
        let i25 = (0..e.len()).find(|&i| db(i) < -25.0).unwrap();
        3.0 * (i25 - i5) as f64 / sr
    }

    #[test]
    fn hall_reverberation_times_follow_the_spec() {
        let spec = RoomSpec::concert_hall(0.78, 0.38);
        let sr = 44100.0;
        let ir = compute(&spec, sr);
        for &fc in &[250.0, 1000.0, 4000.0] {
            let want = spec.rt_at(fc);
            let got = band_rt(&ir.ir[0][0], sr, fc);
            assert!(
                (got / want - 1.0).abs() < 0.2,
                "RT60 at {fc} Hz: {got:.2} s, want {want:.2} s"
            );
        }
        assert!(ir.ir.iter().flatten().flatten().all(|x| x.is_finite()));
    }
}
