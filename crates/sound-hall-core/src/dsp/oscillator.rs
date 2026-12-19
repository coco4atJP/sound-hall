use std::f32::consts::TAU;
use std::sync::OnceLock;

use super::math::{wrap_phase, Rng};

/// Supported oscillator waveforms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Waveform {
    Sine,
    Triangle,
    Saw,
    Square,
    Pulse(f32),
    WhiteNoise,
    PinkNoise,
}

/// 2-point polynomial band-limited step (PolyBLEP) residual for discontinuity anti-aliasing.
#[inline]
pub fn poly_blep(t: f32, dt: f32) -> f32 {
    if dt <= 0.0 || dt >= 0.5 {
        return 0.0;
    }
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

// Symmetric, zero-delay bandlimited step and ramp residuals. Periodic
// oscillators know both sides of each edge, so even a long kernel adds no
// latency. Keep the cheap two-point poly_blep for waveguide exciters.
const RADIUS: usize = 20;
const RESOLUTION: usize = 64;
const END: usize = RADIUS * RESOLUTION;
type Edges = [[f32; 2]; END + 1];

fn edges() -> &'static Edges {
    static EDGES: OnceLock<Edges> = OnceLock::new();
    EDGES.get_or_init(|| {
        // Integrate a Blackman-windowed sinc backwards from its zero tail.
        // The 0.43 cycles/sample corner leaves room for the transition
        // before Nyquist. Only t >= 0 is needed (odd step, even ramp).
        use std::f64::consts::PI;
        let mut table = [[0.0; 2]; END + 1];
        let h = |t: f64| {
            let x = t * (2.0 * PI * 0.43);
            let w = PI * t / RADIUS as f64;
            let sinc = if t == 0.0 { 1.0 } else { x.sin() / x };
            sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
        };
        let dt = 1.0 / RESOLUTION as f64;
        let (mut prev, mut step, mut ramp) = (0.0, 0.0, 0.0);
        for i in (0..END).rev() {
            let sample = h(i as f64 * dt);
            let next = step - (sample + prev) * (0.5 * dt);
            ramp -= (step + next) * (0.5 * dt);
            step = next;
            prev = sample;
            table[i] = [step as f32, ramp as f32];
        }
        // A unit half-step cancels exactly at a discontinuity.
        let scale = -1.0 / table[0][0];
        for [b, a] in &mut table {
            *b *= scale;
            *a *= scale;
        }
        table
    })
}

#[inline]
fn residual<const RAMP: bool>(phase: f32, dt: f32) -> f32 {
    let radius = dt * RADIUS as f32;
    if dt <= 0.0 || (phase >= radius && 1.0 - phase >= radius) {
        return 0.0;
    }
    let table = edges();
    let scale = RESOLUTION as f32 / dt;
    // Include every overlapping edge at high pitch. Clamping the kernel
    // to the closest one creates new discontinuities during a pitch bend.
    let sum = |mut distance: f32| {
        let mut value = 0.0;
        while distance < radius {
            let t = (distance * scale).min(END as f32);
            let index = (t as usize).min(END - 1);
            let a = table[index][RAMP as usize];
            let b = table[index + 1][RAMP as usize];
            value += a + (b - a) * (t - index as f32);
            distance += 1.0;
        }
        value
    };
    if RAMP {
        dt * (sum(phase) + sum(1.0 - phase))
    } else {
        sum(phase) - sum(1.0 - phase)
    }
}

/// Anti-aliased oscillator with optional phase modulation. The triangle is
/// corrected at both slope changes, with no leaky integrator or startup DC.
#[derive(Clone, Debug)]
pub struct PolyBlepOsc {
    phase: f64,
    rng: Rng,
}

impl PolyBlepOsc {
    pub fn new(seed: u64) -> Self {
        Self {
            phase: 0.0,
            rng: Rng::new(seed),
        }
    }

    pub fn with_phase(mut self, phase: f32) -> Self {
        self.phase = wrap_phase(phase) as f64;
        self
    }

    #[inline]
    pub fn reset(&mut self, phase: f32) {
        self.phase = wrap_phase(phase) as f64;
    }

    #[inline]
    pub fn phase(&self) -> f32 {
        self.phase as f32
    }

    /// Computes normalized phase increment `dt = freq / sr`.
    #[inline]
    pub fn dt(freq: f32, sample_rate: f32) -> f32 {
        (freq / sample_rate.max(1.0)).clamp(0.0, 0.49)
    }

    /// Pitch with no upper clamp. Taper inaudible partials near Nyquist
    /// while tracking their phase through bends. The second result is the
    /// taper gain, also used in the organ's drawbar normalization.
    #[inline]
    pub(crate) fn next_tuned(&mut self, waveform: Waveform, dt: f32) -> (f32, f32) {
        if dt <= 0.44 || matches!(waveform, Waveform::WhiteNoise | Waveform::PinkNoise) {
            return (self.next_sample(waveform, dt), 1.0);
        }
        if dt >= 0.49 {
            self.phase = (self.phase + dt as f64).fract();
            return (0.0, 0.0);
        }
        let t = (0.49 - dt) * 20.0;
        let gain = t * t * (3.0 - 2.0 * t);
        (self.next_sample(waveform, dt) * gain, gain)
    }

    /// Renders one sample and advances phase by `dt`.
    #[inline]
    pub fn next_sample(&mut self, waveform: Waveform, dt: f32) -> f32 {
        self.next_sample_pm(waveform, dt, 0.0)
    }

    /// Renders one sample with phase modulation (`pm_radians`) and advances phase by `dt`.
    #[inline]
    pub fn next_sample_pm(&mut self, waveform: Waveform, dt: f32, pm_radians: f32) -> f32 {
        let dt = dt.clamp(0.0, 0.49);
        let p = if pm_radians != 0.0 {
            wrap_phase(self.phase() + pm_radians / TAU)
        } else {
            self.phase as f32
        };

        let out = match waveform {
            Waveform::Sine => (p * TAU).sin(),
            Waveform::Saw => 2.0 * p - 1.0 - residual::<false>(p, dt),
            Waveform::Square | Waveform::Pulse(_) => {
                let w = match waveform {
                    Waveform::Pulse(width) => width.clamp(0.05, 0.95),
                    _ => 0.5,
                };
                let shifted = if p < w { p - w + 1.0 } else { p - w };
                let pulse = if p < w { 2.0 } else { 0.0 };
                pulse - 2.0 * w + residual::<false>(p, dt) - residual::<false>(shifted, dt)
            }
            Waveform::Triangle => {
                let shifted = if p < 0.5 { p + 0.5 } else { p - 0.5 };
                1.0 - 4.0 * (p - 0.5).abs()
                    + 4.0 * (residual::<true>(p, dt) - residual::<true>(shifted, dt))
            }
            Waveform::WhiteNoise => self.rng.next_f32_bipolar(),
            Waveform::PinkNoise => self.rng.next_pink(),
        };

        self.phase += dt as f64;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveforms_stay_bounded() {
        let sr = 44100.0;
        let dt = PolyBlepOsc::dt(440.0, sr);
        let waves = [
            Waveform::Sine,
            Waveform::Triangle,
            Waveform::Saw,
            Waveform::Square,
            Waveform::Pulse(0.25),
            Waveform::WhiteNoise,
            Waveform::PinkNoise,
        ];
        for w in waves {
            let mut osc = PolyBlepOsc::new(123);
            for _ in 0..2000 {
                let s = osc.next_sample(w, dt);
                assert!(s.is_finite() && s.abs() <= 2.05, "out={s} for {w:?}");
            }
        }
    }
}
