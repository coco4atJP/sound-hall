//! Physically based room acoustics.
//!
//! [`room_ir`] computes the impulse responses of a real-sized hall between sound sources
//! on its stage and a stereo microphone pair in the audience, the way acoustics software
//! does, instead of building a reverb out of feedback delay lines:
//!
//! * **Early and early-late reflections** come from the image-source method in a shoebox
//!   room, kept discrete out to a room-size-independent window (at least 180 ms) before
//!   cross-fading into the diffuse tail. Each reflection loses energy and treble with every
//!   bounce, arrives at the two microphones at slightly different times and levels (spaced,
//!   angled cardioids), and is split into a specular path and a short scattered noise burst.
//!   Scattering is frequency dependent: each bounce order is divided by a power-complementary
//!   crossover into a bass band with little scattering (specular, modal ringing lasts
//!   longer) and a treble band with strong scattering (the highs diffuse much earlier), with
//!   complementary specular/scattered energy per band.
//! * **Room modes** in the bass (axial and tangential eigenmodes of the shoebox up to
//!   120 Hz) are synthesized as damped sinusoids. Their amplitudes are weighted by the
//!   source and microphone mode shapes and their decay follows `rt_at(f)`. They replace part
//!   of the energy of the lowest octave noise bands, so the bass rings and beats on the
//!   hall's actual eigenfrequencies instead of sounding like smooth noise.
//! * **The late reverberation** is a stochastic diffuse field: noise
//!   whose level follows the room's energy density `4πc/V` and decays per octave band with
//!   that band's reverberation time (walls and air absorb treble faster), while the two
//!   microphone signals keep the frequency-dependent coherence of a real diffuse field
//!   (correlated in the bass, independent in the treble). In large halls a fraction of
//!   the diffuse field fills gaps between sparse early reflections. The rest rises
//!   as the late image sources fade out.
//!
//! The raw image-source window is capped by order and reach, and the modal bank by mode
//! count, keeping computation deterministic (fixed-seed RNG) and fast; results are cached
//! by [`room_ir`].

use std::sync::{Arc, Mutex};

use super::math::Rng;

const C: f64 = 343.0;
/// Minimum length of the discrete image-source window (seconds), independent of room size.
const MIN_DISCRETE_WINDOW: f64 = 0.18;
/// Fraction of the discrete window where the discrete -> diffuse crossfade begins.
const CROSSFADE_START_FRACTION: f64 = 0.75;
/// Crossover between the low-scattering bass band and high-scattering treble band (Hz).
const SCATTER_CROSSOVER_HZ: f64 = 700.0;
/// Highest room mode frequency synthesized (Hz).
const MODAL_MAX_HZ: f64 = 120.0;
/// Lowest room mode frequency synthesized (Hz); below the final 40 Hz rumble filter.
const MODAL_MIN_HZ: f64 = 40.0;
/// Upper bound on the number of synthesized room modes.
const MAX_MODAL_MODES: usize = 640;
/// Highest image-source reflection order included.
const MAX_ORDER: usize = 14;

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
        // Mid-band reverberation from a chamber (0.9 s) to a large hall (2.95 s).
        let rt_mid = 0.9 + 2.05 * size;
        let tilt = 0.25 + 0.75 * damp;
        let rt60 = [
            (63.0, 1.18),
            (125.0, 1.14),
            (250.0, 1.07),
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
                [dims[0] * 0.5 - 2.5 * s, stage_y, 1.2],
                [dims[0] * 0.5 + 2.5 * s, stage_y + 0.18, 1.2],
            ],
            mic_centre: [dims[0] * 0.5 + 0.08, stage_y + 7.5 * s, 3.2],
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

    /// Per-bounce scattering probabilities in the bass and treble bands. The treble
    /// scatters more strongly than the bass, as real hall surfaces do.
    fn scattering_bands(&self) -> (f64, f64) {
        let s = self.scattering.clamp(0.0, 0.95);
        let low = (s * 0.35).clamp(0.0, 0.95);
        let high = (s * 1.55).clamp(0.0, 0.95);
        (low, high)
    }

    /// Frequency-dependent per-bounce scattering probability. Used by tests and docs;
    /// the DSP realizes this split with the power-complementary bass/treble crossover.
    #[cfg(test)]
    fn scattering_at(&self, f: f64) -> f64 {
        let (low, high) = self.scattering_bands();
        let x = f / SCATTER_CROSSOVER_HZ;
        low + (high - low) * (x * x) / (1.0 + x * x)
    }
}

/// Impulse responses from each source to each microphone, relative to the direct sound
/// (which is not included: the dry signal plays that part). `[source][mic]`.
pub struct RoomIr {
    pub ir: [[Vec<f32>; 2]; 2],
}

impl RoomIr {
    /// Measure both microphones for equal left/right sends. The total energy of a
    /// discrete unit impulse includes everything up to Nyquist, so normalising by
    /// it would make an unchanged orchestra sound much wetter at 96 or 192 kHz.
    /// Use a broad ~200–2000 Hz passband instead. The unity-peak biquad has white
    /// noise power gain b0, so a delta response measures 1 at every sample rate.
    pub(super) fn centre_power(&self, sr: f32) -> f64 {
        let mut power = 0.0;
        for mic in 0..2 {
            let mut bp = Bq::bandpass(632.4555, 632.4555 / 1800.0, sr as f64);
            for (&l, &r) in self.ir[0][mic].iter().zip(&self.ir[1][mic]) {
                let y = bp.process(l as f64 + r as f64);
                power += 0.5 * y * y / bp.b[0];
            }
        }
        power
    }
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

/// Cosine mode shape along one axis for mode index `n` at position `x`.
fn mode_shape(n: usize, x: f64, len: f64) -> f64 {
    if n == 0 {
        1.0
    } else {
        (n as f64 * std::f64::consts::PI * x / len).cos()
    }
}

/// Damped eigenmode of a rectangular room with source/microphone couplings.
struct RoomMode {
    freq: f64,
    /// Mode-shape product (including orthonormalization) for `[source][mic]`.
    weights: [[f64; 2]; 2],
    /// Fixed-seed initial phase so modes beat rather than constructively clicking.
    phase: f64,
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
    let t_discrete = (1.6 * t_mix)
        .max(MIN_DISCRETE_WINDOW)
        .min(0.9 * len as f64 / sr);
    let t_fade_start = (CROSSFADE_START_FRACTION * t_discrete)
        .max(t_mix)
        .min(t_discrete);
    let beta = spec.mean_reflection();
    let (s_low, s_high) = spec.scattering_bands();
    // Model the obstruction of low grazing paths by occupied seating. The
    // floor bounce would otherwise dominate the return and comb-filter the
    // direct signal. A little early diffuse field represents scattering from
    // players, stands and seats before the room reaches full mixing density.
    // Smaller spaces build up closely spaced paths earlier and need less fill.
    let early_share =
        (0.44 * spec.scattering * ((t_mix - 0.05) / 0.05).clamp(0.0, 1.0)).clamp(0.0, 0.45);
    let floor_shadow = (-3.0 * spec.scattering.clamp(0.0, 1.0)).exp();
    let discrete_gain = (1.0 - early_share).sqrt();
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
                spec.mic_centre[0] + side * 0.5 * spec.mic_spacing,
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

    // Early/early-late buffers only need to cover the discrete window plus the filter and
    // burst tails; keeping them short makes per-order filtering cheap.
    let early_len = (((t_discrete * sr).ceil() as usize) + (0.05 * sr) as usize + 32).min(len);

    let mut out: [[Vec<f64>; 2]; 2] =
        core::array::from_fn(|_| core::array::from_fn(|_| vec![0.0; len]));

    // Frequency-dependent scattering: per order, the specular and scattered streams are
    // split by a power-complementary bilinear one-pole crossover and given the cumulative
    // specular/scattered energy fractions of that order in each band.
    let xover_c = (std::f64::consts::PI * SCATTER_CROSSOVER_HZ / sr).tan();
    let xb = xover_c / (1.0 + xover_c);
    let xd = (xover_c - 1.0) / (xover_c + 1.0);

    for (si, src) in spec.sources.iter().enumerate() {
        let mut spec_by_order = vec![vec![vec![0.0_f64; early_len]; 2]; MAX_ORDER + 1];
        let mut scat_by_order = vec![vec![vec![0.0_f64; early_len]; 2]; MAX_ORDER + 1];
        let mut order_used = [false; MAX_ORDER + 1];
        let reach = C * (t_discrete + t_ref);
        let max_n = (MAX_ORDER as i32 / 2 + 1).max(1);
        let kx = ((reach / (2.0 * spec.dims[0])).ceil() as i32 + 1).clamp(1, max_n);
        let ky = ((reach / (2.0 * spec.dims[1])).ceil() as i32 + 1).clamp(1, max_n);
        let kz = ((reach / (2.0 * spec.dims[2])).ceil() as i32 + 1).clamp(1, max_n);
        for nx in -kx..=kx {
            for ny in -ky..=ky {
                for nz in -kz..=kz {
                    for u in 0..8u32 {
                        let (ux, uy, uz) = ((u & 1) as i32, ((u >> 1) & 1) as i32, (u >> 2) as i32);
                        let hits = (2 * nx - ux).unsigned_abs()
                            + (2 * ny - uy).unsigned_abs()
                            + (2 * nz - uz).unsigned_abs();
                        if hits == 0 || hits as usize > MAX_ORDER {
                            continue; // the direct sound, or beyond the capped order
                        }
                        let img = [
                            (1 - 2 * ux) as f64 * src[0] + 2.0 * nx as f64 * spec.dims[0],
                            (1 - 2 * uy) as f64 * src[1] + 2.0 * ny as f64 * spec.dims[1],
                            (1 - 2 * uz) as f64 * src[2] + 2.0 * nz as f64 * spec.dims[2],
                        ];
                        let order = hits as usize;
                        for (mi, (pos, axis)) in mics.iter().enumerate() {
                            let d = sub(img, *pos);
                            let r = norm(d);
                            if r <= 1e-6 {
                                continue;
                            }
                            let t = r / C - t_ref;
                            if !(0.0..t_discrete).contains(&t) {
                                continue;
                            }
                            // Discrete reflections stay full through the early-late field,
                            // then fade into the diffuse tail over the last quarter of the
                            // discrete window.
                            let w_early = if t <= t_fade_start {
                                1.0
                            } else {
                                let x = ((t - t_fade_start)
                                    / (t_discrete - t_fade_start).max(1e-6))
                                .clamp(0.0, 1.0);
                                (0.5 * std::f64::consts::PI * x).cos()
                            };
                            let floor_gain = if order == 1 && img[2] < 0.0 {
                                floor_shadow
                            } else {
                                1.0
                            };
                            let base = beta.powi(hits as i32) * cardioid(*axis, d) * r_ref / r
                                * w_early
                                * discrete_gain
                                * floor_gain;
                            if base.abs() < 1e-12 {
                                continue;
                            }
                            order_used[order] = true;
                            add_impulse(&mut spec_by_order[order][mi], t * sr, base);
                            // Diffusely scattered part: a short, energy-normalized noise
                            // burst whose length grows with the number of bounces.
                            let tau = ((0.0005 + 0.0002 * hits as f64) * sr).clamp(4.0, 0.004 * sr);
                            let n = ((3.5 * tau).ceil() as usize).max(8);
                            let denom =
                                (1.0 - (-2.0 * n as f64 / tau).exp()) / (1.0 - (-2.0 / tau).exp());
                            let burst_gain = 1.0 / denom.max(1e-12).sqrt();
                            let start = (t * sr).floor() as usize;
                            let decay_step = (-1.0 / tau).exp();
                            let sc = &mut scat_by_order[order][mi];
                            let mut w = burst_gain;
                            for k in 0..n {
                                let idx = start + k;
                                if idx >= early_len {
                                    break;
                                }
                                sc[idx] += base * w * gauss(&mut rng);
                                w *= decay_step;
                            }
                        }
                    }
                }
            }
        }

        // Wall absorption: one gentle low-pass per bounce, applied only over the early
        // window where the image-source streams are nonzero.
        let pole = (-2.0 * std::f64::consts::PI * spec.wall_corner / sr)
            .exp()
            .clamp(0.0, 0.999_999);
        for (order, chans) in spec_by_order.iter_mut().enumerate() {
            if order == 0 || !order_used[order] {
                continue;
            }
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
        for (order, chans) in scat_by_order.iter_mut().enumerate() {
            if order == 0 || !order_used[order] {
                continue;
            }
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

        // Split each order's specular and scattered streams into bass and treble with the
        // power-complementary crossover, with cumulative per-band scattering fractions.
        for order in 1..=MAX_ORDER {
            if !order_used[order] {
                continue;
            }
            let keep_low = (1.0 - s_low).powi(order as i32);
            let keep_high = (1.0 - s_high).powi(order as i32);
            let g_spec_low = keep_low.sqrt();
            let g_spec_high = keep_high.sqrt();
            let g_scat_low = (1.0 - keep_low).max(0.0).sqrt();
            let g_scat_high = (1.0 - keep_high).max(0.0).sqrt();
            for mi in 0..2 {
                let spec = &spec_by_order[order][mi];
                let scat = &scat_by_order[order][mi];
                let mut lp_s = 0.0;
                let mut x1_s = 0.0;
                let mut lp_c = 0.0;
                let mut x1_c = 0.0;
                let out_ch = &mut out[si][mi];
                for i in 0..early_len {
                    let xs = spec[i];
                    let lps = xb * xs + xb * x1_s - xd * lp_s;
                    x1_s = xs;
                    lp_s = lps;
                    let hps = xs - lps;
                    let xc = scat[i];
                    let lpc = xb * xc + xb * x1_c - xd * lp_c;
                    x1_c = xc;
                    lp_c = lpc;
                    let hpc = xc - lpc;
                    out_ch[i] +=
                        lps * g_spec_low + hps * g_spec_high + lpc * g_scat_low + hpc * g_scat_high;
                }
            }
        }
    }

    // Earliest reflection: floor bounce to the nearest capsule. Start the
    // scattered field here, keeping the space before the first arrival clear.
    let first = {
        let mut f = f64::MAX;
        for src in &spec.sources {
            let img = [src[0], src[1], -src[2]];
            for (p, _) in &mics {
                f = f.min(norm(sub(img, *p)) / C - t_ref);
            }
        }
        f.max(0.0)
    };
    // The remaining diffuse field and the modal bank take over gradually
    // as the image sources fade. The two diffuse shares add in power.
    let ramp_start = (t_fade_start - 0.25 * (t_discrete - t_fade_start)).max(first);
    let ramp_span = (t_discrete - ramp_start).max(1e-6);
    let ramp: Vec<f64> = (0..len)
        .map(|i| {
            let t = i as f64 / sr;
            let r = ((t - ramp_start) / ramp_span).clamp(0.0, 1.0);
            let diffuse = (0.5 * std::f64::consts::PI * r).sin();
            let onset = ((t - first) / (0.2 * t_mix).max(0.001)).clamp(0.0, 1.0);
            let early = (0.5 * std::f64::consts::PI * onset).sin();
            (early_share * early * early + (1.0 - early_share) * diffuse * diffuse).sqrt()
        })
        .collect();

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

    // Fraction of the two lowest diffuse bands replaced by the modal bank. The bass then
    // rings at the room's eigenfrequencies instead of being smooth noise.
    let modes = build_modes(spec, &mics);
    let modal_share = |fc: f64| -> f64 {
        if modes.is_empty() {
            0.0 // No coupled resonance can replace the diffuse bass in this room.
        } else if fc <= 63.0 {
            0.70
        } else if fc <= 125.0 {
            0.55
        } else {
            0.0
        }
    };
    let mut removed = [[0.0_f64; 2]; 2];

    for (si, _src) in spec.sources.iter().enumerate() {
        let noise: [Vec<f64>; 2] =
            core::array::from_fn(|_| (0..len).map(|_| gauss(&mut rng)).collect());
        for &fc in &centres {
            let rt = spec.rt_at(fc);
            // Diffuse-field coherence of the capsule pair at this frequency.
            let k = 2.0 * std::f64::consts::PI * fc / C * spec.mic_spacing;
            let sinc = if k.abs() < 1e-9 { 1.0 } else { k.sin() / k };
            let coh = (0.75 * sinc).clamp(0.0, 0.75);
            let filt = Bq::bandpass(fc, q, sr);
            let (fb0, fb1, fb2, fa0, fa1) = (filt.b[0], filt.b[1], filt.b[2], filt.a[0], filt.a[1]);
            // Inline the two biquad states: this inner loop runs over the whole IR for
            // every band and source, and keeps the octave noise bands phase-coherent.
            let (mut ax1, mut ax2, mut ay1, mut ay2) = (0.0_f64, 0.0, 0.0, 0.0);
            let (mut bx1, mut bx2, mut by1, mut by2) = (0.0_f64, 0.0, 0.0, 0.0);
            let decay = -6.907_755 / (rt * sr);
            let decay_step = decay.exp();
            let mut env = ((t_ref * sr) * decay).exp();
            let share = modal_share(fc);
            let keep = (1.0 - share).sqrt();
            let cross = (1.0 - coh * coh).sqrt();
            let noise0 = &noise[0];
            let noise1 = &noise[1];
            let [out0, out1] = &mut out[si];
            for i in 0..len {
                let x0 = noise0[i];
                let y0 = fb0 * x0 + fb1 * ax1 + fb2 * ax2 - fa0 * ay1 - fa1 * ay2;
                ax2 = ax1;
                ax1 = x0;
                ay2 = ay1;
                ay1 = y0;
                let x1 = noise1[i];
                let y1 = fb0 * x1 + fb1 * bx1 + fb2 * bx2 - fa0 * by1 - fa1 * by2;
                bx2 = bx1;
                bx1 = x1;
                by2 = by1;
                by1 = y1;
                let a = y0 * band_norm;
                let b = y1 * band_norm;
                let env_i = level * ramp[i] * env;
                let sl = env_i * a;
                let sr_ = env_i * (coh * a + cross * b);
                if share > 0.0 {
                    removed[si][0] += share * sl * sl;
                    removed[si][1] += share * sr_ * sr_;
                    out0[i] += sl * keep;
                    out1[i] += sr_ * keep;
                } else {
                    out0[i] += sl;
                    out1[i] += sr_;
                }
                env *= decay_step;
            }
        }
    }

    // Synthesize the damped low-frequency room modes (axial + tangential, up to 120 Hz).
    // The modes are band-limited to 120 Hz, so they are rendered at a decimated rate and
    // linearly interpolated back up: this keeps hundreds of modes cheap even in debug builds.
    let total_removed: f64 = removed.iter().flatten().sum();
    if !modes.is_empty() && total_removed > 1e-20 {
        let decim = ((sr / 2000.0).floor() as usize).clamp(1, 32);
        let dt_low = decim as f64 / sr;
        let low_len = len.div_ceil(decim) + 2;
        let low_ramp: Vec<f64> = (0..low_len)
            .map(|k| {
                let t = k as f64 * dt_low;
                let r = ((t - ramp_start) / ramp_span).clamp(0.0, 1.0);
                (0.5 * std::f64::consts::PI * r).sin()
            })
            .collect();
        let mut lm00 = vec![0.0_f64; low_len];
        let mut lm01 = vec![0.0_f64; low_len];
        let mut lm10 = vec![0.0_f64; low_len];
        let mut lm11 = vec![0.0_f64; low_len];
        let k_start = ((ramp_start / dt_low).ceil() as usize).min(low_len);
        for mode in &modes {
            let sigma = 6.907_755 / spec.rt_at(mode.freq);
            let r = (-sigma * dt_low).exp();
            let wstep = 2.0 * std::f64::consts::PI * mode.freq * dt_low;
            let phase0 = wstep * k_start as f64 + mode.phase;
            let y0 = phase0.sin();
            let y1 = r * (phase0 + wstep).sin();
            let a2 = 2.0 * r * wstep.cos();
            let b2 = r * r;
            // Fold the decay before the discrete onset and the 1/ω impulse weight into
            // the coupling; 1/ω keeps the modal energy density flat across frequency.
            let r_start = (-sigma * k_start as f64 * dt_low).exp();
            let base = r_start / mode.freq;
            let a00 = base * mode.weights[0][0];
            let a01 = base * mode.weights[0][1];
            let a10 = base * mode.weights[1][0];
            let a11 = base * mode.weights[1][1];
            let mut ym2 = y0;
            let mut ym1 = y1;
            // SAFETY: all four buffers have `low_len` elements and the loop index stays in
            // `k_start..low_len`; all four pointers are distinct local `Vec`s.
            unsafe {
                let p00 = lm00.as_mut_ptr();
                let p01 = lm01.as_mut_ptr();
                let p10 = lm10.as_mut_ptr();
                let p11 = lm11.as_mut_ptr();
                let pr = low_ramp.as_ptr();
                for k in k_start..low_len {
                    let ys = ym2 * *pr.add(k);
                    *p00.add(k) += ys * a00;
                    *p01.add(k) += ys * a01;
                    *p10.add(k) += ys * a10;
                    *p11.add(k) += ys * a11;
                    let yn = a2 * ym1 - b2 * ym2;
                    ym2 = ym1;
                    ym1 = yn;
                }
            }
        }
        // Linear interpolation from the ~2 kHz modal rate to the full sample rate is
        // accurate to well below the noise floor for modes below 120 Hz and avoids a
        // costly full-rate sinusoid loop.
        let mut modal = vec![[0.0_f64; 4]; len];
        let mut raw_energy = 0.0;
        for k in 0..low_len.saturating_sub(1) {
            let start = k * decim;
            if start >= len {
                break;
            }
            for j in 0..decim {
                let i = start + j;
                if i >= len {
                    break;
                }
                let f = j as f64 / decim as f64;
                let g = 1.0 - f;
                let v = [
                    g * lm00[k] + f * lm00[k + 1],
                    g * lm01[k] + f * lm01[k + 1],
                    g * lm10[k] + f * lm10[k + 1],
                    g * lm11[k] + f * lm11[k + 1],
                ];
                raw_energy += v[0] * v[0] + v[1] * v[1] + v[2] * v[2] + v[3] * v[3];
                modal[i] = v;
            }
        }
        let scale = (total_removed / raw_energy.max(1e-30)).sqrt();
        for (i, m) in modal.iter().enumerate() {
            out[0][0][i] += m[0] * scale;
            out[0][1][i] += m[1] * scale;
            out[1][0][i] += m[2] * scale;
            out[1][1][i] += m[3] * scale;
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

/// Enumerates axial and tangential room modes up to [`MODAL_MAX_HZ`], with source/mic
/// mode-shape couplings. The list is capped deterministically at [`MAX_MODAL_MODES`].
fn build_modes(spec: &RoomSpec, mics: &[([f64; 3], [f64; 3])]) -> Vec<RoomMode> {
    let [lx, ly, lz] = spec.dims;
    let vol = spec.volume().max(1e-6);
    let idx_cap =
        |dim: f64| -> usize { ((2.0 * MODAL_MAX_HZ * dim / C).floor() as usize).clamp(1, 48) };
    let (n_x, n_y, n_z) = (idx_cap(lx), idx_cap(ly), idx_cap(lz));
    let mut rng = Rng::new(0x0AC0_0572);
    let mut modes = Vec::new();
    for nx in 0..=n_x {
        for ny in 0..=n_y {
            for nz in 0..=n_z {
                let count = (nx > 0) as usize + (ny > 0) as usize + (nz > 0) as usize;
                if count != 1 && count != 2 {
                    continue; // DC, oblique modes (axial + tangential only)
                }
                let freq = 0.5
                    * C
                    * (((nx as f64) / lx).powi(2)
                        + ((ny as f64) / ly).powi(2)
                        + ((nz as f64) / lz).powi(2))
                    .sqrt();
                if !(MODAL_MIN_HZ..=MODAL_MAX_HZ).contains(&freq) {
                    continue;
                }
                // Orthonormal mode normalization sqrt(2^k / V) makes every included mode
                // carry the same average energy in a diffuse field.
                let norm = (2.0_f64.powi(count as i32) / vol).sqrt();
                let mut weights = [[0.0_f64; 2]; 2];
                for (row, source) in weights.iter_mut().zip(&spec.sources) {
                    let ps = mode_shape(nx, source[0], lx)
                        * mode_shape(ny, source[1], ly)
                        * mode_shape(nz, source[2], lz);
                    for (weight, (mic, _)) in row.iter_mut().zip(mics) {
                        let pm = mode_shape(nx, mic[0], lx)
                            * mode_shape(ny, mic[1], ly)
                            * mode_shape(nz, mic[2], lz);
                        *weight = norm * ps * pm;
                    }
                }
                let coupling: f64 = weights.iter().flatten().map(|w| w * w).sum();
                if coupling < 1e-18 {
                    continue;
                }
                let phase = rng.next_f32_unipolar() as f64 * 2.0 * std::f64::consts::PI;
                modes.push(RoomMode {
                    freq,
                    weights,
                    phase,
                });
            }
        }
    }
    if modes.len() > MAX_MODAL_MODES {
        modes.sort_by(|a, b| {
            let ea: f64 = a.weights.iter().flatten().map(|w| w * w).sum();
            let eb: f64 = b.weights.iter().flatten().map(|w| w * w).sum();
            eb.partial_cmp(&ea).unwrap_or(std::cmp::Ordering::Equal)
        });
        modes.truncate(MAX_MODAL_MODES);
    }
    modes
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
    fn small_room_without_modes_preserves_diffuse_bass() {
        // Even the lowest axial frequency is above the modal bank's 120 Hz ceiling.
        let mut spec = RoomSpec::concert_hall(0.5, 0.5);
        spec.dims = [1.30, 1.20, 1.10];
        spec.sources = [[0.37, 0.27, 0.42], [0.84, 0.31, 0.47]];
        spec.mic_centre = [0.67, 0.88, 0.63];
        spec.mic_spacing = 0.16;
        spec.rt60 = vec![(63.0, 0.30), (16000.0, 0.30)];
        assert!(build_modes(&spec, &[(spec.mic_centre, [0.0; 3]); 2]).is_empty());
        let sr = 44_100.0;
        let ir = room_ir(&spec, sr as f32);
        let energy = |frequency| {
            ir.ir
                .iter()
                .flatten()
                .map(|channel| {
                    let mut bp = Bq::bandpass(frequency, 3.0, sr);
                    channel
                        .iter()
                        .take((0.15 * sr) as usize)
                        .map(|&v| bp.process(v as f64).powi(2))
                        .skip((0.08 * sr) as usize)
                        .sum::<f64>()
                })
                .sum::<f64>()
        };
        // The deterministic IR is about 0.19 with full bass, versus 0.16 when
        // the two low bands lose energy to a nonexistent modal bank.
        let ratio = energy(85.0) / energy(250.0);
        assert!(ratio > 0.175, "late diffuse bass ratio: {ratio}");
    }

    #[test]
    fn ipsilateral_capsule_receives_the_first_reflection_sooner() {
        let spec = RoomSpec::concert_hall(0.78, 0.38);
        let ir = room_ir(&spec, 44100.0);
        // The near capsule should lead by several samples for each stage
        // position. Reversing either the capsules or the inputs breaks this.
        for (side, paths) in ir.ir.iter().enumerate() {
            let onset = |mic: usize| paths[mic].iter().position(|x| x.abs() > 0.002).unwrap();
            assert!(onset(side) + 3 < onset(1 - side));
        }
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

    fn window_kurtosis_crest(ir: &[f32], sr: f64, t0: f64, t1: f64) -> (f64, f64) {
        let i0 = (t0 * sr) as usize;
        let i1 = ((t1 * sr) as usize).min(ir.len());
        let seg: Vec<f64> = ir[i0..i1].iter().map(|&x| x as f64).collect();
        let m2 = seg.iter().map(|x| x * x).sum::<f64>() / seg.len() as f64;
        let m4 = seg.iter().map(|x| x.powi(4)).sum::<f64>() / seg.len() as f64;
        let peak = seg.iter().map(|x| x.abs()).fold(0.0_f64, f64::max);
        let kurt = if m2 > 0.0 { m4 / (m2 * m2) } else { 0.0 };
        (kurt, peak / m2.sqrt().max(1e-30))
    }

    #[test]
    fn late_early_reflections_stay_peaky() {
        // A Gaussian diffuse tail has kurtosis 3 and crest factor ~3.5; the 80-150 ms
        // window must still contain distinct reflections for both small and large halls.
        for spec in [
            RoomSpec::concert_hall(0.78, 0.38),
            RoomSpec::concert_hall(0.0, 0.35),
        ] {
            let sr = 44100.0;
            let ir = compute(&spec, sr);
            assert!(ir.ir.iter().flatten().flatten().all(|x| x.is_finite()));
            let (kurt, crest) = window_kurtosis_crest(&ir.ir[0][0], sr, 0.08, 0.15);
            assert!(
                kurt > 4.5,
                "80-150 ms kurtosis {kurt:.2} should exceed a smooth noise tail"
            );
            assert!(
                crest > 4.5,
                "80-150 ms crest factor {crest:.2} should exceed a smooth noise tail"
            );
        }
    }

    /// Windowed single-frequency DFT power of an impulse response.
    fn spectrum_power(ir: &[f32], sr: f64, f: f64, t0: f64, t1: f64) -> f64 {
        let i0 = (t0 * sr) as usize;
        let i1 = ((t1 * sr) as usize).min(ir.len());
        let n = (i1 - i0) as f64;
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let mut re = 0.0;
        let mut im = 0.0;
        for (i, &sample) in ir.iter().enumerate().skip(i0).take(i1 - i0) {
            let t = (i - i0) as f64;
            let win = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * t / n).cos();
            let x = sample as f64 * win;
            re += x * (w * i as f64).cos();
            im -= x * (w * i as f64).sin();
        }
        (re * re + im * im) / (n * n)
    }

    #[test]
    fn room_modes_create_low_frequency_spectral_peaks() {
        // A small room has well-separated axial/tangential modes in the modal band, making
        // the discrete modal spectrum visible against the remaining diffuse noise.
        let mut spec = RoomSpec::concert_hall(0.0, 0.35);
        spec.dims = [4.5, 3.6, 3.0];
        spec.sources = [[1.7, 1.1, 1.0], [2.8, 1.3, 1.0]];
        spec.mic_centre = [2.1, 2.5, 1.5];
        let sr = 44100.0;
        let ir = compute(&spec, sr);
        assert!(ir.ir.iter().flatten().flatten().all(|x| x.is_finite()));

        let [lx, ly, lz] = spec.dims;
        let max_n = |dim: f64| ((2.0 * MODAL_MAX_HZ * dim / C).ceil() as usize).max(1);
        let mut freqs = Vec::new();
        for nx in 0..=max_n(lx) {
            for ny in 0..=max_n(ly) {
                for nz in 0..=max_n(lz) {
                    let kind = (nx > 0) as usize + (ny > 0) as usize + (nz > 0) as usize;
                    if kind != 1 && kind != 2 {
                        continue;
                    }
                    let f = 0.5
                        * C
                        * (((nx as f64) / lx).powi(2)
                            + ((ny as f64) / ly).powi(2)
                            + ((nz as f64) / lz).powi(2))
                        .sqrt();
                    if (45.0..=115.0).contains(&f) {
                        freqs.push(f);
                    }
                }
            }
        }
        freqs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut unique = Vec::new();
        for f in freqs {
            if unique.last().is_none_or(|&prev| (f - prev) > 0.5) {
                unique.push(f);
            }
        }
        assert!(
            unique.len() >= 5,
            "room should have several modes in 45-115 Hz"
        );
        let midpoints: Vec<f64> = unique.windows(2).map(|w| 0.5 * (w[0] + w[1])).collect();
        let ch = &ir.ir[0][0];
        let e_eigen: f64 = unique
            .iter()
            .map(|&f| spectrum_power(ch, sr, f, 0.15, 0.8))
            .sum::<f64>()
            / unique.len() as f64;
        let e_between: f64 = midpoints
            .iter()
            .map(|&f| spectrum_power(ch, sr, f, 0.15, 0.8))
            .sum::<f64>()
            / midpoints.len() as f64;
        assert!(
            e_eigen > 1.35 * e_between,
            "energy at eigenfrequencies {e_eigen:.3e} vs between them {e_between:.3e}"
        );
    }

    #[test]
    fn surface_scattering_rises_with_frequency() {
        let spec = RoomSpec::concert_hall(0.78, 0.38);
        let low = spec.scattering_at(125.0);
        let mid = spec.scattering_at(1000.0);
        let high = spec.scattering_at(8000.0);
        assert!(low > 0.0 && low < mid && mid < high);
        let (s_low, s_high) = spec.scattering_bands();
        assert!(s_high > 3.0 * s_low);
    }
}
