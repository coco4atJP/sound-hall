use std::f32::consts::TAU;

use super::convolver::StereoConvolver;
use super::math::flush_denormal;
use super::room::{room_ir, RoomSpec};
use super::waveguide::DelayLine;

/// Cheap quadrature sine oscillator (rotating phasor) for slow modulation.
///
/// Produces `sin` and `cos` of the same phase with two multiplies per sample, and
/// renormalises periodically so its amplitude never drifts.
#[derive(Clone, Debug)]
struct QuadLfo {
    re: f32,
    im: f32,
    c: f32,
    s: f32,
    counter: u32,
}

impl QuadLfo {
    fn new(rate_hz: f32, phase: f32, sr: f32) -> Self {
        let w = TAU * rate_hz / sr.max(8000.0);
        let p = TAU * phase;
        Self {
            re: p.cos(),
            im: p.sin(),
            c: w.cos(),
            s: w.sin(),
            counter: 0,
        }
    }

    /// Advances one sample and returns `(sin, cos)`.
    #[inline]
    fn next(&mut self) -> (f32, f32) {
        let re = self.re * self.c - self.im * self.s;
        let im = self.re * self.s + self.im * self.c;
        self.re = re;
        self.im = im;
        self.counter = self.counter.wrapping_add(1);
        if self.counter & 0x3FF == 0 {
            let norm = (re * re + im * im).sqrt().max(1e-6);
            self.re /= norm;
            self.im /= norm;
        }
        (self.im, self.re)
    }
}

/// Lush stereo chorus: two modulated taps per side with quadrature LFOs.
///
/// Two taps at different base delays and rates average out the obvious "seasick"
/// pitch wobble of a single-tap chorus while keeping the shimmer and width.
#[derive(Clone, Debug)]
pub struct StereoChorus {
    left_delay: DelayLine,
    right_delay: DelayLine,
    lfo_a: QuadLfo,
    lfo_b: QuadLfo,
    sr: f32,
    mix: f32,
}

impl StereoChorus {
    const BASE_A_MS: f32 = 8.5;
    const BASE_B_MS: f32 = 13.5;
    const DEPTH_A_MS: f32 = 2.4;
    const DEPTH_B_MS: f32 = 3.1;

    pub fn new(sr: f32) -> Self {
        let sr = sr.max(8000.0);
        let max_samples = ((sr * 0.06) as usize).max(256);
        Self {
            left_delay: DelayLine::new(max_samples),
            right_delay: DelayLine::new(max_samples),
            lfo_a: QuadLfo::new(0.43, 0.0, sr),
            lfo_b: QuadLfo::new(0.71, 0.37, sr),
            sr,
            mix: 0.28,
        }
    }

    pub fn set_mix(&mut self, mix: f32) {
        self.mix = if mix.is_finite() {
            mix.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    pub fn mix(&self) -> f32 {
        self.mix
    }

    pub fn reset(&mut self) {
        self.left_delay.clear();
        self.right_delay.clear();
        self.lfo_a = QuadLfo::new(0.43, 0.0, self.sr);
        self.lfo_b = QuadLfo::new(0.71, 0.37, self.sr);
    }

    #[inline]
    pub fn process(&mut self, left_in: f32, right_in: f32, _sr: f32) -> (f32, f32) {
        self.left_delay.write(left_in);
        self.right_delay.write(right_in);

        if self.mix <= 1e-4 {
            return (0.0, 0.0);
        }

        let ms = 0.001 * self.sr;
        let (sa, ca) = self.lfo_a.next();
        let (sb, cb) = self.lfo_b.next();
        // Left uses sin, right uses cos (90 deg) of each LFO for a wide, stable image
        let la = (Self::BASE_A_MS + sa * Self::DEPTH_A_MS) * ms;
        let lb = (Self::BASE_B_MS + sb * Self::DEPTH_B_MS) * ms;
        let ra = (Self::BASE_A_MS + ca * Self::DEPTH_A_MS) * ms;
        let rb = (Self::BASE_B_MS - cb * Self::DEPTH_B_MS) * ms;

        let w_l = self.left_delay.read_frac(la) + self.left_delay.read_frac(lb);
        let w_r = self.right_delay.read_frac(ra) + self.right_delay.read_frac(rb);
        let g = self.mix * core::f32::consts::FRAC_1_SQRT_2;
        (w_l * g, w_r * g)
    }
}

/// Concert-hall reverb by convolution with a physically computed hall response.
///
/// The hall (see [`super::room`]) is a real-sized room with frequency-dependent wall and air
/// absorption, image-source early reflections with surface scattering and a statistically
/// exact diffuse tail, picked up by an angled pair of spaced cardioid microphones. The left
/// and right send channels are two sources on the stage, so instruments keep their place in
/// the reverberation. Long responses are applied with low-latency partitioned convolution.
pub struct HallReverb {
    sr: f32,
    /// Both stage positions to both microphones, as one stereo matrix.
    conv: StereoConvolver,
    hp_l: [f32; 4],
    hp_r: [f32; 4],
    hp_b: [f32; 3],
    hp_a: [f32; 2],
    gain: f32,
    room_size: f32,
    damp: f32,
    wet_mix: f32,
    width: f32,
}

impl core::fmt::Debug for HallReverb {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HallReverb")
            .field("room_size", &self.room_size)
            .field("damp", &self.damp)
            .field("wet_mix", &self.wet_mix)
            .finish()
    }
}

impl HallReverb {
    /// Wet energy of a unit impulse on both sends at full mix: keeps the engine's
    /// established send/return balance.
    const TARGET_ENERGY: f32 = 2.6;

    pub fn new(sr: f32) -> Self {
        let sr = sr.max(8000.0);
        // Send high-pass (2nd order, 80 Hz): a hall reverberates bass too, but sub-bass
        // build-up only muddies the mix.
        let w = TAU * 80.0 / sr;
        let alpha = w.sin() / (2.0 * 0.7);
        let cw = w.cos();
        let a0 = 1.0 + alpha;
        let mut rev = Self {
            sr,
            conv: StereoConvolver::new(&[0.0], &[0.0]),
            hp_l: [0.0; 4],
            hp_r: [0.0; 4],
            hp_b: [
                (1.0 + cw) / 2.0 / a0,
                -(1.0 + cw) / a0,
                (1.0 + cw) / 2.0 / a0,
            ],
            hp_a: [-2.0 * cw / a0, (1.0 - alpha) / a0],
            gain: 1.0,
            room_size: 0.78,
            damp: 0.38,
            wet_mix: 0.30,
            width: 0.9,
        };
        rev.update_tank();
        rev
    }

    /// Recomputes (or fetches from the cache) the hall for `room_size` and `damp`.
    fn update_tank(&mut self) {
        let spec = RoomSpec::concert_hall(self.room_size, self.damp);
        let room = room_ir(&spec, self.sr);
        let [l, r] = &room.ir;
        self.conv = StereoConvolver::matrix(&l[0], &r[0], &l[1], &r[1]);
        let energy = |a: &[f32], b: &[f32]| -> f32 {
            a.iter().zip(b).map(|(x, y)| (x + y) * (x + y)).sum::<f32>()
        };
        let e = 0.5 * (energy(&l[0], &r[0]) + energy(&l[1], &r[1]));
        self.gain = (Self::TARGET_ENERGY / e.max(1e-12)).sqrt();
    }

    pub fn set_mix(&mut self, mix: f32) {
        self.wet_mix = if mix.is_finite() {
            mix.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    pub fn mix(&self) -> f32 {
        self.wet_mix
    }

    pub fn set_room_size(&mut self, room_size: f32) {
        let next = if room_size.is_finite() {
            room_size.clamp(0.1, 0.96)
        } else {
            0.78
        };
        if (next - self.room_size).abs() < 1e-4 {
            return;
        }
        self.room_size = next;
        self.update_tank();
    }

    pub fn set_damp(&mut self, damp: f32) {
        let next = if damp.is_finite() {
            damp.clamp(0.0, 0.95)
        } else {
            0.38
        };
        if (next - self.damp).abs() < 1e-4 {
            return;
        }
        self.damp = next;
        self.update_tank();
    }

    pub fn reset(&mut self) {
        self.conv.reset();
        self.hp_l = [0.0; 4];
        self.hp_r = [0.0; 4];
    }

    #[inline]
    fn highpass(b: &[f32; 3], a: &[f32; 2], s: &mut [f32; 4], x: f32) -> f32 {
        let y = b[0] * x + b[1] * s[0] + b[2] * s[1] - a[0] * s[2] - a[1] * s[3];
        *s = [x, s[0], flush_denormal(y), s[2]];
        y
    }

    /// Processes wet send input `(left, right)` and returns wet stereo reverb output.
    #[inline]
    pub fn process_send(&mut self, left_send: f32, right_send: f32) -> (f32, f32) {
        if self.wet_mix <= 1e-4 {
            return (0.0, 0.0);
        }
        let xl = Self::highpass(&self.hp_b, &self.hp_a, &mut self.hp_l, left_send);
        let xr = Self::highpass(&self.hp_b, &self.hp_a, &mut self.hp_r, right_send);
        let (wl, wr) = self.conv.process(xl, xr);
        let (wl, wr) = (wl * self.gain, wr * self.gain);
        let wet1 = self.wet_mix * (self.width * 0.5 + 0.5);
        let wet2 = self.wet_mix * ((1.0 - self.width) * 0.5);
        (wl * wet1 + wr * wet2, wr * wet1 + wl * wet2)
    }
}

/// Stereo-linked feedforward compressor for the gentle master-bus mode.
///
/// A compressor before the brickwall limiter lets dense material ride down musically instead
/// of relying on the limiter to catch every peak. The detector is linked across both
/// channels (the louder side drives both gains) so the stereo image stays stable, and a
/// soft knee rounds the transition into compression. There is deliberately no makeup gain:
/// engaging compression lowers the output slightly, and A/B loudness matching is done after
/// rendering so the dynamics change can be judged fairly.
#[derive(Clone, Debug)]
pub struct MasterCompressor {
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    /// Linear detector level where the soft knee starts (below this the gain stays 1.0).
    knee_start: f32,
    attack_coeff: f32,
    release_coeff: f32,
    gain: f32,
}

impl MasterCompressor {
    /// Gentle master preset: -13 dBFS threshold, 2:1 ratio, 6 dB soft knee,
    /// 10 ms attack and 150 ms release.
    pub const GENTLE_THRESHOLD_DB: f32 = -13.0;
    pub const GENTLE_RATIO: f32 = 2.0;
    pub const GENTLE_KNEE_DB: f32 = 6.0;
    pub const GENTLE_ATTACK_MS: f32 = 10.0;
    pub const GENTLE_RELEASE_MS: f32 = 150.0;

    /// Creates a stereo-linked feedforward compressor. Non-finite or out-of-range
    /// parameters fall back to the gentle preset defaults / safe bounds.
    pub fn new(
        sr: f32,
        threshold_db: f32,
        ratio: f32,
        knee_db: f32,
        attack_ms: f32,
        release_ms: f32,
    ) -> Self {
        let sr = if sr.is_finite() {
            sr.max(8000.0)
        } else {
            44100.0
        };
        let threshold_db = if threshold_db.is_finite() {
            threshold_db.clamp(-60.0, 0.0)
        } else {
            Self::GENTLE_THRESHOLD_DB
        };
        let ratio = if ratio.is_finite() {
            ratio.clamp(1.0, 20.0)
        } else {
            Self::GENTLE_RATIO
        };
        let knee_db = if knee_db.is_finite() {
            knee_db.clamp(0.0, 24.0)
        } else {
            Self::GENTLE_KNEE_DB
        };
        let attack_ms = if attack_ms.is_finite() {
            attack_ms.clamp(0.05, 500.0)
        } else {
            Self::GENTLE_ATTACK_MS
        };
        let release_ms = if release_ms.is_finite() {
            release_ms.clamp(1.0, 5000.0)
        } else {
            Self::GENTLE_RELEASE_MS
        };
        let knee_start_db = threshold_db - 0.5 * knee_db;
        Self {
            threshold_db,
            ratio,
            knee_db,
            knee_start: 10.0_f32.powf(knee_start_db / 20.0),
            attack_coeff: 1.0 - (-1.0 / (0.001 * attack_ms * sr)).exp(),
            release_coeff: 1.0 - (-1.0 / (0.001 * release_ms * sr)).exp(),
            gain: 1.0,
        }
    }

    /// The gentle master-bus preset used by `MasterDynamics::Gentle`.
    pub fn gentle(sr: f32) -> Self {
        Self::new(
            sr,
            Self::GENTLE_THRESHOLD_DB,
            Self::GENTLE_RATIO,
            Self::GENTLE_KNEE_DB,
            Self::GENTLE_ATTACK_MS,
            Self::GENTLE_RELEASE_MS,
        )
    }

    /// Current smoothed gain factor (1.0 = untouched); useful for metering.
    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn reset(&mut self) {
        self.gain = 1.0;
    }

    /// Static gain reduction (positive dB) for a detector level in dBFS.
    #[inline]
    fn reduction_db(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        let half_knee = 0.5 * self.knee_db;
        let slope = 1.0 - 1.0 / self.ratio;
        if over <= -half_knee {
            0.0
        } else if over >= half_knee {
            over * slope
        } else {
            // Quadratic soft knee joining the unprocessed and compressed curves smoothly.
            let x = over + half_knee;
            slope * x * x / (2.0 * self.knee_db)
        }
    }

    /// Processes one stereo frame, returning the compressed `(left, right)`.
    #[inline]
    pub fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        let l = if left.is_finite() { left } else { 0.0 };
        let r = if right.is_finite() { right } else { 0.0 };
        let peak = l.abs().max(r.abs());
        let target = if peak <= self.knee_start {
            1.0
        } else {
            let level_db = 20.0 * peak.max(1e-9).log10();
            let reduction = self.reduction_db(level_db);
            if reduction > 0.0 {
                10.0_f32.powf(-reduction / 20.0)
            } else {
                1.0
            }
        };
        let coeff = if target < self.gain {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.gain = (self.gain + (target - self.gain) * coeff).clamp(0.0, 1.0);
        (l * self.gain, r * self.gain)
    }
}

/// Stereo-linked look-ahead brickwall limiter for the master bus.
///
/// Instead of waveshaping peaks (which distorts), it computes the gain each sample needs to
/// stay below the ceiling, holds the minimum over the look-ahead window, releases smoothly,
/// and averages the gain over the window so reductions ramp in *before* the peak arrives.
/// Below the ceiling it is bit-transparent.
#[derive(Clone, Debug)]
pub struct MasterLimiter {
    ceiling: f32,
    lookahead: usize,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    req_ring: Vec<f32>,
    avg_ring: Vec<f32>,
    pos: usize,
    avg_sum: f64,
    applied_gain: f32,
    release_coeff: f32,
    env: f32,
}

impl Default for MasterLimiter {
    fn default() -> Self {
        Self::new(44100.0)
    }
}

impl MasterLimiter {
    /// Ceiling of -0.5 dBFS.
    pub const CEILING: f32 = 0.944;

    pub fn new(sr: f32) -> Self {
        let sr = if sr.is_finite() {
            sr.max(8000.0)
        } else {
            44100.0
        };
        let lookahead = ((0.0015 * sr) as usize).max(8);
        Self {
            ceiling: Self::CEILING,
            lookahead,
            delay_l: vec![0.0; lookahead],
            delay_r: vec![0.0; lookahead],
            req_ring: vec![1.0; lookahead],
            avg_ring: vec![1.0; lookahead],
            pos: 0,
            avg_sum: lookahead as f64,
            applied_gain: 1.0,
            release_coeff: (-1.0 / (0.12 * sr)).exp(),
            env: 1.0,
        }
    }

    /// Latency introduced by the look-ahead, in samples.
    pub fn latency(&self) -> usize {
        self.lookahead - 1
    }

    /// Replaces the limiter ceiling. Non-finite input restores [`Self::CEILING`]; finite
    /// values are clamped to `0.001..=1.0` so the limiter always keeps a valid threshold.
    pub fn set_ceiling(&mut self, ceiling: f32) {
        self.ceiling = if ceiling.is_finite() {
            ceiling.clamp(0.001, 1.0)
        } else {
            Self::CEILING
        };
        // Recompute the requests for buffered audio, but preserve the waveform, delay,
        // and envelope history across a live change.
        for i in 0..self.lookahead {
            let peak = self.delay_l[i].abs().max(self.delay_r[i].abs());
            self.req_ring[i] = Self::required_gain(peak, self.ceiling);
        }
    }

    #[inline]
    fn required_gain(peak: f32, ceiling: f32) -> f32 {
        if peak > ceiling {
            ceiling / peak
        } else {
            1.0
        }
    }

    /// Current linear limiter ceiling (default [`Self::CEILING`] = 0.944 ≈ -0.5 dBFS).
    pub fn ceiling(&self) -> f32 {
        self.ceiling
    }

    /// Current gain reduction factor (1.0 = no limiting).
    pub fn gain(&self) -> f32 {
        self.applied_gain
    }

    pub fn reset(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.req_ring.fill(1.0);
        self.avg_ring.fill(1.0);
        self.pos = 0;
        self.avg_sum = self.lookahead as f64;
        self.env = 1.0;
        self.applied_gain = 1.0;
    }

    #[inline]
    pub fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        let l = if left.is_finite() { left } else { 0.0 };
        let r = if right.is_finite() { right } else { 0.0 };
        let n = self.lookahead;
        let pos = self.pos;

        let peak = l.abs().max(r.abs());
        self.req_ring[pos] = Self::required_gain(peak, self.ceiling);

        // Minimum required gain over the look-ahead window
        let mut min_req = 1.0_f32;
        for &g in &self.req_ring {
            min_req = min_req.min(g);
        }

        // Instant attack (the averaging below smooths it), exponential release
        self.env = if min_req < self.env {
            min_req
        } else {
            min_req + (self.env - min_req) * self.release_coeff
        };

        // Moving average over the window -> gain ramps reach `min_req` exactly on the peak
        self.avg_sum += (self.env - self.avg_ring[pos]) as f64;
        self.avg_ring[pos] = self.env;
        let gain = (self.avg_sum / n as f64) as f32;

        // Delay audio by n - 1 samples
        let read = (pos + 1) % n;
        let delayed_l = self.delay_l[read];
        let delayed_r = self.delay_r[read];
        // A newly lowered ceiling cannot retroactively change the look-ahead average.
        // Enforce it immediately with linked gain, not individual sample clipping.
        self.applied_gain = gain.min(self.req_ring[read]);
        let out_l = delayed_l * self.applied_gain;
        let out_r = delayed_r * self.applied_gain;
        self.delay_l[pos] = l;
        self.delay_r[pos] = r;
        self.pos = read;

        (out_l.clamp(-1.0, 1.0), out_r.clamp(-1.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum_sq / samples.len() as f64).sqrt() as f32
    }

    #[test]
    fn compressor_is_transparent_below_threshold_and_finite_safe() {
        let sr = 44100.0;
        let mut comp = MasterCompressor::gentle(sr);
        // Peak 0.05 = -26 dBFS, well below the -13 dBFS threshold.
        for i in 0..4000 {
            let x = 0.05 * (i as f32 * TAU * 440.0 / sr).sin();
            let (l, r) = comp.process(x, x);
            assert!((l - x).abs() < 1e-7 && (r - x).abs() < 1e-7);
        }
        assert!((comp.gain() - 1.0).abs() < 1e-7);

        let (l, r) = comp.process(f32::NAN, f32::INFINITY);
        assert!(l.is_finite() && r.is_finite());
        assert!((comp.gain() - 1.0).abs() < 1e-6);

        // Reset restores unity gain after compression.
        let mut comp = MasterCompressor::gentle(sr);
        for _ in 0..(sr as usize / 5) {
            comp.process(0.8, -0.8);
        }
        assert!(
            comp.gain() < 0.9,
            "compressor should reduce: {}",
            comp.gain()
        );
        comp.reset();
        assert_eq!(comp.gain(), 1.0);
    }

    #[test]
    fn compressor_reduces_loud_tone_and_links_stereo() {
        let sr = 44100.0;
        let frames = (sr * 0.5) as usize;
        let tail_start = frames / 2;

        let mut comp = MasterCompressor::gentle(sr);
        let mut in_l = Vec::with_capacity(frames);
        let mut out_l = Vec::with_capacity(frames);
        let mut out_r = Vec::with_capacity(frames);
        for i in 0..frames {
            let x = 0.6 * (i as f32 * TAU * 110.0 / sr).sin();
            // Right is 10x quieter, so on its own it would be below the threshold.
            let (l, r) = comp.process(x, 0.1 * x);
            assert!(l.is_finite() && r.is_finite());
            in_l.push(x);
            out_l.push(l);
            out_r.push(r);
        }
        assert!(comp.gain() < 0.95, "gain={}", comp.gain());
        let in_rms = rms(&in_l[tail_start..]);
        let out_l_rms = rms(&out_l[tail_start..]);
        let out_r_rms = rms(&out_r[tail_start..]);
        assert!(
            out_l_rms < in_rms * 0.9,
            "output RMS {out_l_rms} should be below input RMS {in_rms}"
        );

        // Stereo link: the louder left channel drives the gain for both, so the quiet
        // right channel is reduced by the same factor (out_r == 0.1 * out_l).
        for i in tail_start..frames {
            assert!(
                (out_r[i] - 0.1 * out_l[i]).abs() < 1e-5,
                "right channel not linked at frame {i}"
            );
        }
        assert!(
            out_r_rms < 0.1 * in_rms * 0.9,
            "linked right channel should be attenuated too"
        );

        // A quiet right channel alone stays transparent, confirming the left drives it.
        let mut solo = MasterCompressor::gentle(sr);
        let mut quiet_r = Vec::with_capacity(frames);
        for i in 0..frames {
            let x = 0.6 * (i as f32 * TAU * 110.0 / sr).sin();
            let (_, r) = solo.process(0.0, 0.1 * x);
            quiet_r.push(r);
        }
        assert!((solo.gain() - 1.0).abs() < 1e-6);
        let expected = rms(&in_l[tail_start..]) * 0.1;
        assert!((rms(&quiet_r[tail_start..]) - expected).abs() < 1e-4);
    }

    #[test]
    fn limiter_ceiling_setter_clamps_and_handles_nan() {
        let sr = 44100.0;
        let mut lim = MasterLimiter::new(sr);
        assert_eq!(lim.ceiling(), MasterLimiter::CEILING);
        lim.set_ceiling(f32::NAN);
        assert_eq!(lim.ceiling(), MasterLimiter::CEILING);
        lim.set_ceiling(5.0);
        assert_eq!(lim.ceiling(), 1.0);
        lim.set_ceiling(0.0);
        assert_eq!(lim.ceiling(), 0.001);

        lim.set_ceiling(0.5);
        assert_eq!(lim.ceiling(), 0.5);
        let mut max_out = 0.0_f32;
        for i in 0..4000 {
            let x = 2.0 * (i as f32 * TAU * 110.0 / sr).sin();
            let (l, r) = lim.process(x, -x);
            max_out = max_out.max(l.abs()).max(r.abs());
        }
        assert!(max_out <= 0.5 + 1e-3, "max_out={max_out}");
    }

    #[test]
    fn live_ceiling_reduces_queued_audio_without_flushing_delay() {
        let mut lim = MasterLimiter::new(44100.0);
        let latency = lim.latency();
        for _ in 0..latency {
            assert_eq!(lim.process(0.75, -0.375), (0.0, 0.0));
        }

        lim.set_ceiling(0.25);
        for frame in 0..latency {
            let (l, r) = lim.process(0.0, 0.0);
            assert!(l > 0.0 && l <= 0.25, "queued frame {frame}: {l}");
            assert_eq!(r, -0.5 * l, "stereo gain at frame {frame}");
            assert!((lim.gain() * 0.75 - l).abs() < 1e-7);
        }
        assert_eq!(lim.process(0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn limiter_is_transparent_below_ceiling_and_bounds_peaks() {
        let sr = 44100.0;
        let mut lim = MasterLimiter::new(sr);
        let lat = lim.latency();
        let input: Vec<f32> = (0..4000)
            .map(|i| 0.5 * (i as f32 * TAU * 440.0 / sr).sin())
            .collect();
        let out: Vec<f32> = input.iter().map(|&x| lim.process(x, x).0).collect();
        for i in lat..input.len() {
            assert!((out[i] - input[i - lat]).abs() < 1e-6);
        }

        let mut lim = MasterLimiter::new(sr);
        let mut max_out = 0.0_f32;
        for i in 0..20000 {
            let x = 3.0 * (i as f32 * TAU * 110.0 / sr).sin();
            let (l, r) = lim.process(x, -x);
            max_out = max_out.max(l.abs()).max(r.abs());
        }
        assert!(
            max_out <= MasterLimiter::CEILING + 1e-3,
            "max_out={max_out}"
        );
    }

    #[test]
    fn reverb_tail_is_stable_and_decays() {
        let sr = 44100.0;
        let mut rev = HallReverb::new(sr);
        rev.set_mix(1.0);
        let mut energy_early = 0.0_f32;
        let mut energy_late = 0.0_f32;
        for i in 0..(sr as usize * 6) {
            let x = if i < 64 { 1.0 } else { 0.0 };
            let (l, r) = rev.process_send(x, x);
            assert!(l.is_finite() && r.is_finite());
            if i < sr as usize / 2 {
                energy_early += l * l + r * r;
            } else if i > sr as usize * 5 {
                energy_late += l * l + r * r;
            }
        }
        assert!(energy_early > 1e-4);
        assert!(energy_late < energy_early * 1e-4, "tail must decay");
    }
}
