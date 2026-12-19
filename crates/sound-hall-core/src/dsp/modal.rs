use std::f32::consts::{PI, TAU};

use super::math::{flush_denormal, Rng};
use super::oscillator::PolyBlepOsc;

/// Maximum number of resonant modes in a `ModalBank`.
pub const MAX_MODES: usize = 32;

/// Strike-position convention: `0.0` is the centre of the vibrating surface (neutral
/// coupling), `1.0` is the rim/edge.
pub const STRIKE_CENTER: f32 = 0.0;
/// Strike-position convention: rim/edge strike.
pub const STRIKE_EDGE: f32 = 1.0;

/// Single damped modal resonator specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeSpec {
    /// Frequency ratio relative to note fundamental (e.g. 1.0, 2.756, 5.404).
    pub ratio: f32,
    /// Relative initial modal amplitude.
    pub amp: f32,
    /// Exponential time constant (seconds) for this mode.
    pub decay: f32,
}

impl ModeSpec {
    pub const fn new(ratio: f32, amp: f32, decay: f32) -> Self {
        Self { ratio, amp, decay }
    }
}

/// Bank of up to [`MAX_MODES`] parallel 2-pole resonant modes with mallet/hammer excitation.
///
/// Mode gains combine the table amplitude with a velocity-dependent spectral tilt and a
/// strike-position nodal pattern, then are normalised to the authored gain norm of the active
/// modes. Velocity and position redistribute timbre without erasing the authored level. Close-frequency modes (beating doublets) are kept as
/// separate resonators — nothing is merged or deduplicated — so they beat naturally in the
/// rendered signal.
#[derive(Clone, Debug)]
pub struct ModalBank {
    specs: [ModeSpec; MAX_MODES],
    mode_count: usize,
    g: [f32; MAX_MODES],
    a1: [f32; MAX_MODES],
    a2: [f32; MAX_MODES],
    y1: [f32; MAX_MODES],
    y2: [f32; MAX_MODES],
    active: [bool; MAX_MODES],
    cached_freq: f32,
    cached_sr: f32,
    // Per-voice excitation controls (stored so pitch changes / re-excitation recompute gains)
    velocity: f32,
    strike_position: f32,
    // Mallet excitation state
    exc_pos: usize,
    exc_len: usize,
    exc_norm: f32,
    pitched_hardness: Option<f32>,
    inv_sigma: f32,
    noise_amt: f32,
    rng: Rng,
    // Optional tremolo (e.g. vibraphone motor)
    tremolo_lfo: PolyBlepOsc,
    tremolo_hz: f32,
    tremolo_depth: f32,
}

impl ModalBank {
    /// Build a bank with a centered strike.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        modes: &[ModeSpec],
        freq: f32,
        sr: f32,
        velocity: f32,
        mallet_hardness: f32,
        noise_amt: f32,
        tremolo_hz: f32,
        tremolo_depth: f32,
        seed: u64,
    ) -> Self {
        Self::new_with_strike(
            modes,
            freq,
            sr,
            velocity,
            STRIKE_CENTER,
            mallet_hardness,
            noise_amt,
            tremolo_hz,
            tremolo_depth,
            seed,
        )
    }

    /// Build a bank with explicit strike position (center to edge).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_strike(
        modes: &[ModeSpec],
        freq: f32,
        sr: f32,
        velocity: f32,
        strike_position: f32,
        mallet_hardness: f32,
        noise_amt: f32,
        tremolo_hz: f32,
        tremolo_depth: f32,
        seed: u64,
    ) -> Self {
        let mut specs = [ModeSpec::new(1.0, 0.0, 0.1); MAX_MODES];
        let count = modes.len().min(MAX_MODES);
        specs[..count].copy_from_slice(&modes[..count]);

        let velocity = velocity.clamp(0.0, 1.0);
        let strike_position = strike_position.clamp(STRIKE_CENTER, STRIKE_EDGE);
        let hardness = (mallet_hardness * (0.55 + 0.45 * velocity)).clamp(0.05, 1.0);
        // Softer mallet -> longer contact time -> warm low-passed attack. The contact can never
        // be so long that the pulse spectrum nulls the fundamental (first zero at 1.5 / T):
        // small, high-pitched bars/blocks get the short contact they physically have.
        let fund_hz = (freq * specs[0].ratio).max(20.0);
        let contact_sec = (0.00035 + (1.0 - hardness) * 0.0045).min(0.6 / fund_hz);
        let exc_len = ((contact_sec * sr).round() as usize).max(4);
        let exc_norm = Self::pulse_norm(exc_len, velocity, fund_hz * exc_len as f32 / sr);

        let mut bank = Self {
            specs,
            mode_count: count,
            g: [0.0; MAX_MODES],
            a1: [0.0; MAX_MODES],
            a2: [0.0; MAX_MODES],
            y1: [0.0; MAX_MODES],
            y2: [0.0; MAX_MODES],
            active: [false; MAX_MODES],
            cached_freq: -1.0,
            cached_sr: -1.0,
            velocity,
            strike_position,
            exc_pos: 0,
            exc_len,
            exc_norm,
            pitched_hardness: None,
            inv_sigma: 0.0,
            noise_amt: noise_amt.clamp(0.0, 1.0),
            rng: Rng::new(seed),
            tremolo_lfo: PolyBlepOsc::new(seed ^ 0xA5A5),
            tremolo_hz,
            tremolo_depth: tremolo_depth.clamp(0.0, 0.95),
        };
        bank.update_coeffs(freq, sr);
        bank
    }

    /// Tuned bars and tines. Drum heads retain the normal half-sine contact.
    #[allow(clippy::too_many_arguments)]
    pub fn new_pitched(
        modes: &[ModeSpec],
        freq: f32,
        sr: f32,
        velocity: f32,
        strike_position: f32,
        mallet_hardness: f32,
        noise_amt: f32,
        tremolo_hz: f32,
        tremolo_depth: f32,
        seed: u64,
    ) -> Self {
        let mut bank = Self::new_with_strike(
            modes,
            freq,
            sr,
            velocity,
            strike_position,
            mallet_hardness,
            noise_amt,
            tremolo_hz,
            tremolo_depth,
            seed,
        );
        // Chimes with a subharmonic hum mode have their level calibrated
        // to a slower hammer and a prime well above the lowest resonance.
        // Normalizing a narrower mallet to the hum would overdrive the prime.
        if modes.first().is_none_or(|mode| mode.ratio < 1.0) {
            return bank;
        }
        bank.pitched_hardness = Some(mallet_hardness);
        bank.prepare_mallet(mallet_hardness);
        bank
    }

    /// A contact lasting exactly 0.6 cycles puts the wood modes at 4× and
    /// 9.2× near two spectral zeros of a half-sine. A Gaussian force pulse
    /// rolls off smoothly and keeps responding to touch in the upper register.
    fn prepare_mallet(&mut self, hardness: f32) {
        let h = (hardness * (0.55 + 0.45 * self.velocity)).clamp(0.0, 1.0);
        let fundamental = (self.cached_freq * self.specs[0].ratio).max(20.0);
        // Width in cycles controls the spectral tilt. Limit the width in
        // seconds for bass notes so the hammer does not linger on the bar.
        let cycles = 0.085 - 0.061 * h;
        let seconds = 0.00085 - 0.00060 * h;
        let sigma = (self.cached_sr / (fundamental / cycles).hypot(1.0 / seconds)).max(0.55);
        self.inv_sigma = sigma.recip();
        self.exc_len = (8.0 * sigma).ceil() as usize;
        // Normalize the sampled, symmetric pulse at the lowest mode. Using
        // its actual discrete response also covers very short contacts.
        let w = TAU * (fundamental / self.cached_sr).min(0.45);
        let mut response = 0.0;
        for i in 0..self.exc_len {
            let offset = i as f32 - (self.exc_len - 1) as f32 * 0.5;
            response += self.mallet_force(offset) * (w * offset).cos();
        }
        self.exc_norm = self.velocity / response.max(0.5);
    }

    #[inline]
    fn mallet_force(&self, offset: f32) -> f32 {
        let z = offset * self.inv_sigma;
        (-0.5 * z * z).exp()
    }

    pub fn update_coeffs(&mut self, freq: f32, sr: f32) {
        let sr = sr.max(8000.0);
        if (freq - self.cached_freq).abs() < 1e-3 && (sr - self.cached_sr).abs() < 1e-2 {
            return;
        }
        self.cached_freq = freq;
        self.cached_sr = sr;

        // Keep the authored gain norm: unit normalisation would make a table
        // intentionally authored 20 dB quieter just as loud as a full-scale one.
        let mut mode_amps = [0.0_f32; MAX_MODES];
        let mut energy = 0.0_f32;
        let mut authored_energy = 0.0_f32;
        for (i, mode_amp) in mode_amps.iter_mut().take(self.mode_count).enumerate() {
            let spec = self.specs[i];
            let f = freq * spec.ratio;
            if f < 18.0 || f >= 0.45 * sr || spec.amp <= 0.0 {
                self.active[i] = false;
                self.g[i] = 0.0;
                continue;
            }
            self.active[i] = true;
            let amp = spec.amp * self.velocity_weight(spec.ratio) * self.strike_weight(i);
            *mode_amp = amp;
            energy += amp * amp;
            authored_energy += spec.amp * spec.amp;
        }
        let gain_comp = if energy > 0.0 {
            (authored_energy / energy).sqrt()
        } else {
            0.0
        };

        for (i, &mode_amp) in mode_amps.iter().take(self.mode_count).enumerate() {
            if !self.active[i] {
                continue;
            }
            let spec = self.specs[i];
            let f = freq * spec.ratio;
            let w = TAU * f / sr;
            // Slightly shorter decay at very high frequencies to mirror physical air/internal damping
            let freq_damp = (440.0 / f.max(120.0)).powf(0.18).clamp(0.35, 1.35);
            let decay = (spec.decay * freq_damp).max(0.003);
            let r = (-1.0 / (decay * sr)).exp().clamp(0.0, 0.99997);
            self.g[i] = mode_amp * gain_comp * w.sin();
            self.a1[i] = 2.0 * r * w.cos();
            self.a2[i] = r * r;
        }
    }

    /// Strike-position coupling for mode `index` (sorted low -> high ratio).
    ///
    /// The model treats mode `i` as having `1 + 0.55 * i` nodal rings/diameters. A strike at
    /// position `p` (0 = centre, 1 = edge) couples as `|cos(pi * p * nodal)|`; modes whose
    /// node lands on the strike point are attenuated, with an 18% floor so they never vanish.
    /// `p = 0` is the neutral setting and leaves every mode at unity.
    #[inline]
    fn strike_weight(&self, index: usize) -> f32 {
        if self.strike_position <= 1e-6 {
            return 1.0;
        }
        let nodal = 1.0 + 0.55 * index as f32;
        let node = (PI * self.strike_position * nodal).cos().abs();
        0.18 + 0.82 * node
    }

    /// Velocity-dependent high-mode excitation: returns 1.0 for the fundamental (and at
    /// full velocity for every mode), lowering the gain of higher-ratio modes smoothly
    /// as velocity decreases. `h = log2(ratio)/3` saturates at ratio 8.
    #[inline]
    fn velocity_weight(&self, ratio: f32) -> f32 {
        let h = (ratio.max(1.0).log2() / 3.0).clamp(0.0, 1.0);
        let bright = 0.15 + 0.85 * self.velocity;
        bright.powf(2.0 * h)
    }

    /// Pulse normalisation: unit integral, then compensate the half-sine pulse spectrum at the
    /// fundamental (`f_t` = f0 · T) so mallet hardness shapes brightness, not overall loudness.
    fn pulse_norm(exc_len: usize, velocity: f32, f_t: f32) -> f32 {
        let mut pulse_sum = 0.0_f32;
        for i in 0..exc_len {
            let t = (i as f32 + 0.5) / exc_len as f32;
            pulse_sum += (PI * t).sin();
        }
        let x = 2.0 * f_t;
        let fund_resp = if (1.0 - x * x).abs() > 1e-3 {
            ((PI * f_t).cos() / (1.0 - x * x)).abs()
        } else {
            PI / 4.0
        };
        let comp = 1.0 / fund_resp.clamp(0.5, 1.0);
        if pulse_sum > 1e-6 {
            velocity * comp / pulse_sum
        } else {
            velocity
        }
    }

    /// Re-excites the modal bank (e.g. for roll or rattle bursts).
    pub fn re_excite(&mut self, velocity: f32) {
        self.exc_pos = 0;
        self.velocity = velocity.clamp(0.0, 1.0);
        // Recompute the velocity-tilted, energy-normalised mode gains at the current pitch.
        let freq = self.cached_freq;
        let sr = self.cached_sr;
        self.cached_freq = -1.0;
        self.update_coeffs(freq, sr);
        if let Some(hardness) = self.pitched_hardness {
            self.prepare_mallet(hardness);
            return;
        }
        let f_t =
            freq.max(20.0) * self.specs[0].ratio * self.exc_len as f32 / self.cached_sr.max(8000.0);
        self.exc_norm = Self::pulse_norm(self.exc_len, self.velocity, f_t);
    }

    /// Renders one mono sample at `freq`.
    #[inline]
    pub fn next_sample(&mut self, freq: f32, sr: f32) -> f32 {
        self.update_coeffs(freq, sr);

        let exc = if self.exc_pos < self.exc_len {
            let noise = self.rng.next_f32_bipolar() * self.noise_amt * self.exc_norm * 0.45;
            let force = if self.pitched_hardness.is_some() {
                let offset = self.exc_pos as f32 - (self.exc_len - 1) as f32 * 0.5;
                self.mallet_force(offset) * (self.exc_norm + noise)
            } else {
                let t = (self.exc_pos as f32 + 0.5) / self.exc_len as f32;
                (PI * t).sin() * self.exc_norm + noise
            };
            self.exc_pos += 1;
            force
        } else {
            0.0
        };

        let mut sum = 0.0_f32;
        for i in 0..self.mode_count {
            if !self.active[i] {
                continue;
            }
            let y =
                flush_denormal(self.g[i] * exc + self.a1[i] * self.y1[i] - self.a2[i] * self.y2[i]);
            self.y2[i] = self.y1[i];
            self.y1[i] = y;
            sum += y;
        }

        if self.tremolo_hz > 0.01 && self.tremolo_depth > 0.001 {
            let dt = PolyBlepOsc::dt(self.tremolo_hz, sr);
            let lfo = 0.5
                + 0.5
                    * self
                        .tremolo_lfo
                        .next_sample(super::oscillator::Waveform::Sine, dt);
            let mod_gain = 1.0 - self.tremolo_depth * (1.0 - lfo);
            sum * mod_gain
        } else {
            sum
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_bank_rings_at_target_pitch() {
        let modes = [
            ModeSpec::new(1.0, 1.0, 0.35),
            ModeSpec::new(3.98, 0.3, 0.12),
            ModeSpec::new(9.2, 0.1, 0.05),
        ];
        let mut bank = ModalBank::new_with_strike(
            &modes,
            440.0,
            44100.0,
            0.9,
            STRIKE_CENTER,
            0.85,
            0.1,
            0.0,
            0.0,
            7,
        );
        let mut max_amp = 0.0_f32;
        for _ in 0..44100 {
            let s = bank.next_sample(440.0, 44100.0);
            assert!(s.is_finite());
            max_amp = max_amp.max(s.abs());
        }
        assert!(max_amp > 0.2, "max_amp={max_amp}");
        let tail = bank.next_sample(440.0, 44100.0).abs();
        assert!(tail < 0.08, "tail should decay, got {tail}");
    }

    fn render_bank(bank: &mut ModalBank, freq: f32, sr: f32, len: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let s = bank.next_sample(freq, sr);
            assert!(s.is_finite(), "non-finite modal sample");
            out.push(s);
        }
        out
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = samples.iter().map(|&s| s * s).sum();
        (sum / samples.len() as f32).sqrt()
    }

    /// High-frequency brightness proxy: RMS of the first difference over RMS of the signal.
    fn brightness(samples: &[f32]) -> f32 {
        let diff: Vec<f32> = samples.windows(2).map(|w| w[1] - w[0]).collect();
        rms(&diff) / rms(samples).max(1e-12)
    }

    fn dft_mag(samples: &[f32], sr: f32, hz: f32) -> f32 {
        let n = samples.len() as f32;
        let w = TAU * hz / sr;
        let (mut re, mut im) = (0.0_f32, 0.0_f32);
        for (k, &x) in samples.iter().enumerate() {
            let win = 0.5 * (1.0 - (TAU * k as f32 / n).cos());
            let ang = w * k as f32;
            re += x * win * ang.cos();
            im -= x * win * ang.sin();
        }
        (re * re + im * im).sqrt()
    }

    #[test]
    fn pitched_mallet_changes_bar_partials_without_shifting_fundamental_level() {
        use crate::{get_preset, SynthEngineKind};
        let SynthEngineKind::ModalPercussion(bar) = get_preset(12).patch else {
            panic!("expected a modal marimba");
        };
        for (sr, freq) in [(22050.0, 330.0), (48000.0, 660.0), (96000.0, 990.0)] {
            let measure = |hardness| {
                let mut bank = ModalBank::new_pitched(
                    bar.modes,
                    freq,
                    sr,
                    0.78,
                    bar.strike_position,
                    hardness,
                    0.0,
                    0.0,
                    0.0,
                    7,
                );
                let signal = render_bank(&mut bank, freq, sr, (sr * 0.075) as usize);
                let main = dft_mag(&signal, sr, freq);
                (main, dft_mag(&signal, sr, 4.0 * freq) / main)
            };
            let (main, wood) = measure(bar.mallet_hardness);
            let (hard_main, hard_wood) = measure(0.98);
            assert!(wood > 0.02 && wood < 0.18, "{freq} Hz, 4× ratio {wood}");
            assert!(hard_wood > 1.55 * wood, "{wood} -> {hard_wood}");
            assert!((hard_main / main - 1.0).abs() < 0.025);
        }
    }

    #[test]
    fn pitched_chime_preserves_the_hammer_level_above_the_hum_mode() {
        use crate::{get_preset, SynthEngineKind};
        let SynthEngineKind::ModalPercussion(chime) = get_preset(14).patch else {
            panic!("expected modal tubular bells");
        };
        let mut bank = ModalBank::new_pitched(
            chime.modes,
            660.0,
            48000.0,
            0.75,
            chime.strike_position,
            chime.mallet_hardness,
            chime.noise_amt,
            0.0,
            0.0,
            7,
        );
        let signal = render_bank(&mut bank, 660.0, 48000.0, 7200);
        let level = rms(&signal);
        assert!((0.04..0.26).contains(&level), "chime level {level}");
    }

    #[test]
    fn pitched_restrike_tracks_new_strength_and_sample_rate() {
        let modes = [ModeSpec::new(1.0, 1.0, 0.20), ModeSpec::new(4.0, 0.35, 0.1)];
        let mut bank = ModalBank::new_pitched(
            &modes,
            440.0,
            48000.0,
            0.95,
            STRIKE_CENTER,
            0.85,
            0.0,
            0.0,
            0.0,
            5,
        );
        let fast = bank.exc_len;
        bank.re_excite(0.3);
        assert!(bank.exc_len > fast);
        let soft = bank.exc_len;
        bank.update_coeffs(440.0, 96000.0);
        bank.re_excite(0.3);
        assert!(bank.exc_len.abs_diff(2 * soft) <= 1);
        assert!(rms(&render_bank(&mut bank, 440.0, 96000.0, 4096)) > 0.05);
    }

    #[test]
    fn max_modes_supports_rich_tables_and_high_modes_render() {
        const { assert!(MAX_MODES >= 24) };
        let sr = 44100.0_f32;
        let freq = 220.0_f32;
        // 24 modes; index 23 (ratio 5.14, above the old 10-mode cap) carries most of the energy.
        let modes: [ModeSpec; 24] = core::array::from_fn(|i| {
            ModeSpec::new(
                1.0 + i as f32 * 0.18,
                if i == 23 {
                    1.0
                } else if i == 0 {
                    0.10
                } else {
                    0.02
                },
                0.35,
            )
        });
        let mut full = ModalBank::new_with_strike(
            &modes,
            freq,
            sr,
            1.0,
            STRIKE_CENTER,
            0.95,
            0.0,
            0.0,
            0.0,
            5,
        );
        let signal = render_bank(&mut full, freq, sr, 8192);
        assert!(rms(&signal) > 1e-4);

        let mut truncated = ModalBank::new_with_strike(
            &modes[..10],
            freq,
            sr,
            1.0,
            STRIKE_CENTER,
            0.95,
            0.0,
            0.0,
            0.0,
            5,
        );
        let trunc_signal = render_bank(&mut truncated, freq, sr, 8192);

        let high_hz = freq * modes[23].ratio;
        let full_high = dft_mag(&signal, sr, high_hz);
        let trunc_high = dft_mag(&trunc_signal, sr, high_hz);
        let full_low = dft_mag(&signal, sr, freq);
        assert!(
            full_high > trunc_high * 2.0,
            "mode 23 (ratio 5.14) must render only when >10 modes are kept: full={full_high} trunc={trunc_high}"
        );
        assert!(
            full_high > full_low * 2.0,
            "high mode should dominate test table: high={full_high} low={full_low}"
        );
    }

    #[test]
    fn authored_modal_level_is_preserved() {
        let render = |amp| {
            let modes = [ModeSpec::new(1.0, amp, 0.3)];
            let mut bank = ModalBank::new_with_strike(
                &modes,
                440.0,
                44100.0,
                1.0,
                STRIKE_CENTER,
                0.8,
                0.0,
                0.0,
                0.0,
                7,
            );
            rms(&render_bank(&mut bank, 440.0, 44100.0, 4096))
        };
        assert!((render(0.1) / render(1.0) - 0.1).abs() < 1e-4);
    }

    #[test]
    fn velocity_excites_higher_modes() {
        let sr = 44100.0_f32;
        let freq = 220.0_f32;
        let modes = [
            ModeSpec::new(1.0, 1.0, 0.50),
            ModeSpec::new(1.5, 0.50, 0.40),
            ModeSpec::new(2.5, 0.45, 0.32),
            ModeSpec::new(4.0, 0.40, 0.25),
            ModeSpec::new(6.0, 0.35, 0.18),
        ];
        let render_vel = |vel: f32| {
            let mut bank = ModalBank::new_with_strike(
                &modes,
                freq,
                sr,
                vel,
                STRIKE_CENTER,
                1.0,
                0.0,
                0.0,
                0.0,
                17,
            );
            render_bank(&mut bank, freq, sr, 11025)
        };
        let soft = render_vel(0.18);
        let hard = render_vel(1.0);
        assert!(rms(&soft) > 1e-4 && rms(&hard) > 1e-4);
        let soft_b = brightness(&soft);
        let hard_b = brightness(&hard);
        assert!(
            hard_b > soft_b * 1.25,
            "high velocity should excite more high-mode energy: soft={soft_b} hard={hard_b}"
        );
    }

    #[test]
    fn strike_position_changes_mode_balance_without_silence() {
        let sr = 44100.0_f32;
        let freq = 110.0_f32;
        let modes: [ModeSpec; 12] = core::array::from_fn(|i| {
            let ratios = [1.0, 1.5, 2.0, 2.44, 3.0, 3.6, 4.2, 5.1, 6.3, 7.8, 9.5, 11.5];
            let amps = [
                1.0, 0.5, 0.45, 0.35, 0.30, 0.25, 0.20, 0.16, 0.12, 0.09, 0.06, 0.04,
            ];
            ModeSpec::new(ratios[i], amps[i], 0.35 - i as f32 * 0.02)
        });
        let render_pos = |pos: f32| {
            let mut bank =
                ModalBank::new_with_strike(&modes, freq, sr, 0.9, pos, 0.95, 0.0, 0.0, 0.0, 23);
            render_bank(&mut bank, freq, sr, 17640)
        };
        let center = render_pos(STRIKE_CENTER);
        let offset = render_pos(0.65);
        assert!(rms(&center) > 1e-3, "center strike must not be silent");
        assert!(rms(&offset) > 1e-3, "off-center strike must not be silent");
        let b_center = brightness(&center);
        let b_offset = brightness(&offset);
        let rel = (b_center - b_offset).abs() / b_center.max(b_offset);
        assert!(
            rel > 0.05,
            "strike position should change mode balance: center={b_center} offset={b_offset} rel={rel}"
        );
    }

    #[test]
    fn close_frequency_doublets_are_both_rendered_and_beat() {
        let sr = 44100.0_f32;
        let freq = 220.0_f32;
        // Two modes 0.4 % apart (0.88 Hz beat) must stay separate resonators.
        let modes = [ModeSpec::new(1.0, 0.5, 2.0), ModeSpec::new(1.004, 0.5, 2.0)];
        let mut bank = ModalBank::new_with_strike(
            &modes,
            freq,
            sr,
            1.0,
            STRIKE_CENTER,
            0.95,
            0.0,
            0.0,
            0.0,
            9,
        );
        let signal = render_bank(&mut bank, freq, sr, (1.4 * sr) as usize);
        let win = (0.08 * sr) as usize;
        let hop = (0.03 * sr) as usize;
        let mut min_rms = f32::INFINITY;
        let mut max_rms = 0.0_f32;
        let mut i = 0;
        while i + win <= signal.len() {
            let r = rms(&signal[i..i + win]);
            min_rms = min_rms.min(r);
            max_rms = max_rms.max(r);
            i += hop;
        }
        assert!(
            max_rms > min_rms * 1.5,
            "detuned mode pair should beat: min={min_rms} max={max_rms}"
        );
    }
}
