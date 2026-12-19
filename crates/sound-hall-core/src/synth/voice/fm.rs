//! Four-operator phase modulation. Oversample the whole graph, not just
//! the carriers: sidebands from a modulator can be folded back by the next
//! operator well before the final output is filtered.

use crate::dsp::math::flush_denormal;
use crate::synth::patch::{FmAlgorithm, FmParams};
use std::f32::consts::{PI, TAU};

// Symmetric half-band FIRs. Only distances 1, 3, 5, ... from the centre
// have nonzero taps. Coefficients from equal-weight Remez with passband
// 0..p, stopband 0.5-p..0.5, normalized for unity DC. The first stage
// can transition more slowly because another 2:1 stage follows.
// 19 taps, p = 0.125. 63 taps, p = 0.214. Combined delay = 17 frames
// including decimation phase. No allocation or block buffering.
const FIRST: [f32; 5] = [0.30774244, -0.07795085, 0.02620032, -0.00711468, 0.00112277];
const SECOND: [f32; 16] = [
    0.3173898,
    -0.10317362,
    0.05885774,
    -0.038951075,
    0.027329033,
    -0.019616623,
    0.01413966,
    -0.010114747,
    0.007_117_688,
    -0.0048888706,
    0.0032515486,
    -0.002074383,
    0.0012535782,
    -0.0007041558,
    0.0003558089,
    -0.00017139189,
];

struct HalfBand<const N: usize> {
    history: [f32; N],
    cursor: usize,
}

impl<const N: usize> HalfBand<N> {
    fn new() -> Self {
        Self {
            history: [0.0; N],
            cursor: 0,
        }
    }

    #[inline]
    fn pair(&mut self, a: f32, b: f32, taps: &[f32]) -> f32 {
        debug_assert!(N.is_power_of_two() && N >= taps.len() * 4);
        self.history[self.cursor] = a;
        self.history[self.cursor + 1] = b;
        self.cursor = (self.cursor + 2) & (N - 1);
        let center = self.cursor + N - taps.len() * 2;
        let mut y = 0.5 * self.history[center & (N - 1)];
        for (i, &h) in taps.iter().enumerate() {
            let d = 2 * i + 1;
            y += h * (self.history[(center - d) & (N - 1)] + self.history[(center + d) & (N - 1)]);
        }
        y
    }
}

pub(super) struct FmBank {
    algorithm: FmAlgorithm,
    feedback: f32,
    // At 4x rate one native feedback delay spans four internal samples.
    history: [f32; 4],
    phases: [f64; 4],
    ratios: [f32; 4],
    fixed: [f32; 4],
    levels: [f32; 4],
    targets: [f32; 4],
    decay: [f32; 4],
    first: HalfBand<32>,
    second: HalfBand<64>,
}

impl FmBank {
    pub(super) fn new(params: &FmParams, velocity: f32, sr: f32) -> Self {
        let levels = params
            .ops
            .map(|op| op.level * (1.0 - op.vel_sens * (1.0 - velocity)));
        Self {
            algorithm: params.algorithm,
            feedback: params.feedback,
            history: [0.0; 4],
            phases: [0.0; 4],
            ratios: params.ops.map(|op| {
                if op.fixed_hz > 0.0 {
                    0.0
                } else {
                    op.ratio * 2.0_f32.powf(op.detune_cents / 1200.0)
                }
            }),
            fixed: params.ops.map(|op| op.fixed_hz),
            levels,
            targets: std::array::from_fn(|i| levels[i] * params.ops[i].sustain),
            decay: params
                .ops
                .map(|op| (-4.5 / (sr * op.decay.max(0.01))).exp()),
            first: HalfBand::new(),
            second: HalfBand::new(),
        }
    }

    #[inline]
    pub(super) fn next(&mut self, hz: f32, sr: f32, timbre: f32) -> f32 {
        let mut increments = [0.0; 4];
        let mut amplitudes = [0.0; 4];
        for i in 0..4 {
            let dt = (self.fixed[i] + hz * self.ratios[i]) / (4.0 * sr);
            increments[i] = dt as f64;
            let target = self.targets[i];
            self.levels[i] = target + (self.levels[i] - target) * self.decay[i];
            // Remove ultrasonic operators as they approach the internal
            // Nyquist limit instead of pinning their pitch to the ceiling.
            amplitudes[i] = self.levels[i] * ((0.5 - dt) * 20.0).clamp(0.0, 1.0);
        }
        let mut samples = [0.0; 4];
        for (out, prev) in samples.iter_mut().zip(&mut self.history) {
            let op =
                |i: usize, pm: f32| (TAU * self.phases[i] as f32 + PI * pm).sin() * amplitudes[i];
            let y3 = op(3, *prev * self.feedback);
            *prev = flush_denormal(y3);
            // CC74 scales only inter-operator modulation. Keep the
            // self-feedback loop stable and the carrier gains intact.
            let pm = |i, x| op(i, x * timbre);
            *out = match self.algorithm {
                FmAlgorithm::Stack4 => pm(0, pm(1, pm(2, y3))),
                FmAlgorithm::Dual2x2 => (pm(2, y3) + pm(0, op(1, 0.0))) * 0.6,
                FmAlgorithm::ThreeToOne => pm(0, y3 + op(2, 0.0) + op(1, 0.0)),
                FmAlgorithm::Parallel => (y3 + op(2, 0.0) + op(1, 0.0) + op(0, 0.0)) * 0.42,
            };
            for (phase, inc) in self.phases.iter_mut().zip(increments) {
                *phase += inc;
                *phase -= phase.floor();
            }
        }
        let [a, b, c, d] = samples;
        let x = self.first.pair(a, b, &FIRST);
        let y = self.first.pair(c, d, &FIRST);
        self.second.pair(x, y, &SECOND)
    }
}
