use std::f32::consts::TAU;

use crate::dsp::filter::{SvfFilter, SvfMode};
use crate::dsp::math::{equal_power_pan, soft_clip, Rng};
use crate::dsp::modal::{ModalBank, ModeSpec};
use crate::dsp::oscillator::{PolyBlepOsc, Waveform};

/// Physical percussion synthesis model kind for GM drums.
#[derive(Clone, Copy, Debug)]
pub enum DrumModelKind {
    Kick {
        f_start: f32,
        f_end: f32,
        pitch_decay: f32,
        body_decay: f32,
        click_amt: f32,
    },
    Snare {
        body_hz: f32,
        body_decay: f32,
        wire_hz: f32,
        wire_q: f32,
        wire_decay: f32,
        snap_amt: f32,
    },
    Clap {
        filter_hz: f32,
        decay: f32,
        spread_sec: f32,
    },
    Tom {
        f_start: f32,
        f_end: f32,
        pitch_decay: f32,
        decay: f32,
        overtone_amp: f32,
    },
    MetallicCymbal {
        base_hz: f32,
        hp_hz: f32,
        bp_hz: f32,
        decay: f32,
        noise_mix: f32,
        bell_mix: f32,
    },
    ModalDrum {
        base_hz: f32,
        modes: &'static [ModeSpec],
        hardness: f32,
        noise_amt: f32,
        /// Strike position: 0.0 = centre (neutral), 1.0 = rim/edge.
        strike_position: f32,
        gain: f32,
    },
    ShakerScrape {
        hp_hz: f32,
        bp_hz: f32,
        q: f32,
        duration: f32,
        ratchet_hz: f32,
        attack_ramp: f32,
    },
    Vibraslap {
        body_hz: f32,
        rattle_hz: f32,
        decay: f32,
    },
    WhistleCuica {
        f_start: f32,
        f_end: f32,
        duration: f32,
        vibrato_hz: f32,
        breath: f32,
    },
}

/// General MIDI Standard Drum Kit instrument specification (notes 35..=81).
#[derive(Clone, Copy, Debug)]
pub struct DrumPatch {
    pub note: u8,
    pub name_en: &'static str,
    pub name_ja: &'static str,
    /// Choke group ID (0 = none; 1 = hi-hat, 2 = whistle, 3 = guiro, 4 = triangle).
    pub choke_group: u8,
    /// Default stereo pan [0.0..1.0].
    pub default_pan: f32,
    pub gain: f32,
    pub model: DrumModelKind,
}

/// Number of inharmonic partials in the metallic cymbal / hi-hat bank.
pub const METALLIC_PARTIALS: usize = 16;

/// One oscillator partial of the metallic drum model.
struct MetallicPartial {
    /// Frequency ratio relative to the patch `base_hz`.
    ratio: f32,
    /// Relative partial amplitude (weights sum to ~1, matching the old 1/6 per-oscillator trim).
    amp: f32,
    /// Partial decay time relative to the patch `decay` (upper modes ring shorter).
    decay_scale: f32,
}

/// Inharmonic bronze-plate partial set for cymbals and hi-hats.
///
/// Ratios follow published modal analyses of struck cymbals (Fletcher & Rossing, *The Physics
/// of Musical Instruments*; Chaigne & Kergomard, *Acoustics of Musical Instruments*): a dense,
/// non-integer mode cluster whose modal density and damping rise with frequency, rather than
/// the near-harmonic ratios of the classic 6-oscillator TR-808 approximation. Two deliberately
/// mistuned pairs — `2.518 / 2.524` and `6.112 / 6.126` (≈0.24 % apart) — beat slowly like
/// the ovality doublets of a real cymbal.
const METALLIC_PARTIAL_TABLE: [MetallicPartial; METALLIC_PARTIALS] = [
    MetallicPartial {
        ratio: 1.000,
        amp: 0.105,
        decay_scale: 1.00,
    },
    MetallicPartial {
        ratio: 1.342,
        amp: 0.095,
        decay_scale: 0.98,
    },
    MetallicPartial {
        ratio: 1.763,
        amp: 0.090,
        decay_scale: 0.95,
    },
    MetallicPartial {
        ratio: 2.118,
        amp: 0.085,
        decay_scale: 0.92,
    },
    MetallicPartial {
        ratio: 2.518,
        amp: 0.080,
        decay_scale: 0.88,
    },
    MetallicPartial {
        ratio: 2.524,
        amp: 0.050,
        decay_scale: 0.88,
    },
    MetallicPartial {
        ratio: 2.893,
        amp: 0.075,
        decay_scale: 0.85,
    },
    MetallicPartial {
        ratio: 3.312,
        amp: 0.070,
        decay_scale: 0.82,
    },
    MetallicPartial {
        ratio: 3.871,
        amp: 0.065,
        decay_scale: 0.78,
    },
    MetallicPartial {
        ratio: 4.512,
        amp: 0.060,
        decay_scale: 0.72,
    },
    MetallicPartial {
        ratio: 5.237,
        amp: 0.055,
        decay_scale: 0.66,
    },
    MetallicPartial {
        ratio: 6.112,
        amp: 0.050,
        decay_scale: 0.60,
    },
    MetallicPartial {
        ratio: 6.126,
        amp: 0.032,
        decay_scale: 0.60,
    },
    MetallicPartial {
        ratio: 7.043,
        amp: 0.045,
        decay_scale: 0.54,
    },
    MetallicPartial {
        ratio: 8.190,
        amp: 0.038,
        decay_scale: 0.48,
    },
    MetallicPartial {
        ratio: 9.530,
        amp: 0.030,
        decay_scale: 0.42,
    },
];

/// Active drum voice instance.
pub struct DrumVoice {
    pub note: u8,
    pub choke_group: u8,
    pub pan: f32,
    pub gain: f32,
    pub age: u64,
    /// Reverb send scale: kicks stay tight and dry, shells and cymbals bloom.
    pub reverb_scale: f32,
    pan_key: f32,
    pan_lr: (f32, f32),
    velocity: f32,
    elapsed: f32,
    choking: bool,
    choke_gain: f32,
    finished: bool,
    model: DrumModelKind,
    oscs: [PolyBlepOsc; METALLIC_PARTIALS],
    bell_osc: PolyBlepOsc,
    metal_gains: [f32; METALLIC_PARTIALS],
    metal_decay: [f32; METALLIC_PARTIALS],
    metal_env: [f32; METALLIC_PARTIALS],
    rng: Rng,
    filter1: SvfFilter,
    filter2: SvfFilter,
    filter3: SvfFilter,
    metal_rolloff: SvfFilter,
    quiet_samples: usize,
    modal: Option<ModalBank>,
}

impl DrumVoice {
    pub fn new(patch: &DrumPatch, velocity_u8: u8, sr: f32, age: u64) -> Self {
        let velocity = (velocity_u8.max(1) as f32 / 127.0).clamp(0.05, 1.0);
        // Steeper-than-linear dynamics (~19 dB from vel 30 to 127), unity at vel 100
        let vel_gain = (velocity / (100.0 / 127.0)).sqrt();
        let seed = age.wrapping_mul(0x517C_C1B7_2722_0A95) ^ (patch.note as u64);
        let modal = match patch.model {
            DrumModelKind::ModalDrum {
                base_hz,
                modes,
                hardness,
                noise_amt,
                strike_position,
                ..
            } => Some(ModalBank::new_with_strike(
                modes,
                base_hz,
                sr,
                velocity,
                strike_position,
                hardness,
                noise_amt,
                0.0,
                0.0,
                seed,
            )),
            _ => None,
        };

        // Metallic partial gains and per-partial decay coefficients are precomputed once per
        // voice. Higher velocities tilt energy toward the upper inharmonic partials; the
        // 16 oscillators are only advanced in the MetallicCymbal render arm.
        let mut metal_gains = [0.0_f32; METALLIC_PARTIALS];
        let mut metal_decay = [0.0_f32; METALLIC_PARTIALS];
        if let DrumModelKind::MetallicCymbal { decay, .. } = patch.model {
            let bright = 0.20 + 0.80 * velocity;
            for (i, partial) in METALLIC_PARTIAL_TABLE.iter().enumerate() {
                let height = i as f32 / (METALLIC_PARTIALS - 1) as f32;
                let tilt = bright.powf(2.0 * height);
                metal_gains[i] = partial.amp * tilt;
                let tau = (decay.max(0.02) * partial.decay_scale).max(0.008);
                metal_decay[i] = (-1.0 / (tau * sr.max(8000.0))).exp();
            }
        }

        // A struck plate excites modes with different initial phases.
        // Keep seeding independent of the stick/noise generator.
        let mut phases = Rng::new(seed ^ 0xBE11_1600);
        let metallic = matches!(patch.model, DrumModelKind::MetallicCymbal { .. });
        let reverb_scale = match patch.model {
            DrumModelKind::Kick { .. } => 0.25,
            DrumModelKind::MetallicCymbal { .. } => 0.75,
            DrumModelKind::ShakerScrape { .. } => 0.8,
            _ => 1.0,
        };
        Self {
            note: patch.note,
            choke_group: patch.choke_group,
            pan: patch.default_pan,
            gain: patch.gain * vel_gain,
            age,
            reverb_scale,
            pan_key: f32::NAN,
            pan_lr: (
                core::f32::consts::FRAC_1_SQRT_2,
                core::f32::consts::FRAC_1_SQRT_2,
            ),
            velocity,
            elapsed: 0.0,
            choking: false,
            choke_gain: 1.0,
            finished: false,
            model: patch.model,
            oscs: core::array::from_fn(|i| {
                let osc = PolyBlepOsc::new(seed ^ ((i as u64 + 1) * 31));
                if metallic {
                    osc.with_phase(phases.next_f32_unipolar())
                } else {
                    osc
                }
            }),
            bell_osc: PolyBlepOsc::new(seed ^ 0xBE11),
            metal_gains,
            metal_decay,
            metal_env: [1.0; METALLIC_PARTIALS],
            rng: Rng::new(seed ^ 0xF00D),
            filter1: SvfFilter::new(),
            filter2: SvfFilter::new(),
            filter3: SvfFilter::new(),
            metal_rolloff: SvfFilter::new(),
            quiet_samples: 0,
            modal,
        }
    }

    pub fn choke(&mut self) {
        self.choking = true;
    }

    /// Equal-power pan gains for this drum given the channel pan (cached until it changes).
    #[inline]
    pub fn pan_gains(&mut self, channel_pan: f32) -> (f32, f32) {
        if channel_pan != self.pan_key {
            self.pan_key = channel_pan;
            self.pan_lr = equal_power_pan((self.pan + (channel_pan - 0.5)).clamp(0.0, 1.0));
        }
        self.pan_lr
    }

    #[inline]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    #[inline]
    pub fn render_sample(&mut self, sr: f32) -> f32 {
        if self.finished {
            return 0.0;
        }
        let sr = sr.max(8000.0);
        let dt = 1.0 / sr;
        self.elapsed += dt;
        let t = self.elapsed;

        if self.choking {
            self.choke_gain -= dt / 0.008;
            if self.choke_gain <= 0.0 {
                self.finished = true;
                return 0.0;
            }
        }

        let s = match self.model {
            DrumModelKind::Kick {
                f_start,
                f_end,
                pitch_decay,
                body_decay,
                click_amt,
            } => {
                let f = f_end + (f_start - f_end) * (-t / pitch_decay.max(0.002)).exp();
                let osc = self.oscs[0].next_sample(Waveform::Sine, PolyBlepOsc::dt(f, sr));
                let body_env = (-t / body_decay.max(0.03)).exp();
                let click = if t < 0.004 {
                    let c = self.rng.next_f32_bipolar() * (1.0 - t / 0.004);
                    self.filter1.process(c, 2200.0, 0.9, sr, SvfMode::BandPass) * click_amt
                } else {
                    0.0
                };
                if t > body_decay * 6.5 {
                    self.finished = true;
                }
                soft_clip((osc * body_env * 1.25 + click) * 1.2)
            }
            DrumModelKind::Snare {
                body_hz,
                body_decay,
                wire_hz,
                wire_q,
                wire_decay,
                snap_amt,
            } => {
                let f = body_hz * (1.0 + 0.85 * (-t / 0.014).exp());
                let body = self.oscs[0].next_sample(Waveform::Sine, PolyBlepOsc::dt(f, sr))
                    * (-t / body_decay.max(0.02)).exp();
                let noise = self.rng.next_f32_bipolar();
                let hp = self
                    .filter1
                    .process(noise, 1400.0, 0.7, sr, SvfMode::HighPass);
                let wires = self
                    .filter2
                    .process(hp, wire_hz, wire_q, sr, SvfMode::BandPass)
                    * (-t / wire_decay.max(0.03)).exp();
                let snap = if t < 0.006 {
                    (1.0 - t / 0.006) * snap_amt * self.rng.next_f32_bipolar()
                } else {
                    0.0
                };
                let max_d = body_decay.max(wire_decay);
                if t > max_d * 6.5 {
                    self.finished = true;
                }
                soft_clip(body * 0.65 + wires * 1.15 + snap)
            }
            DrumModelKind::Clap {
                filter_hz,
                decay,
                spread_sec,
            } => {
                let n = self.rng.next_f32_bipolar();
                let bp = self
                    .filter1
                    .process(n, filter_hz, 1.4, sr, SvfMode::BandPass);
                // 4 staggered hand taps + reverberant tail
                let mut env = 0.0_f32;
                for i in 0..4 {
                    let onset = i as f32 * spread_sec;
                    if t >= onset {
                        let dt_tap = t - onset;
                        let tap_d = if i == 3 { decay } else { 0.011 };
                        let w = if i == 3 { 0.85 } else { 0.75 };
                        env += w * (-dt_tap / tap_d).exp();
                    }
                }
                if t > spread_sec * 3.0 + decay * 6.5 {
                    self.finished = true;
                }
                soft_clip(bp * env * 1.4)
            }
            DrumModelKind::Tom {
                f_start,
                f_end,
                pitch_decay,
                decay,
                overtone_amp,
            } => {
                let f = f_end + (f_start - f_end) * (-t / pitch_decay.max(0.005)).exp();
                let fund = self.oscs[0].next_sample(Waveform::Sine, PolyBlepOsc::dt(f, sr));
                let over = self.oscs[1].next_sample(Waveform::Sine, PolyBlepOsc::dt(f * 1.59, sr))
                    * overtone_amp
                    * (-t / (decay * 0.45)).exp();
                let stick = if t < 0.004 {
                    self.rng.next_f32_bipolar() * (1.0 - t / 0.004) * 0.35
                } else {
                    0.0
                };
                let env = (-t / decay.max(0.04)).exp();
                if t > decay * 6.5 {
                    self.finished = true;
                }
                soft_clip((fund + over) * env + stick)
            }
            DrumModelKind::MetallicCymbal {
                base_hz,
                hp_hz,
                bp_hz,
                decay,
                noise_mix,
                bell_mix,
            } => {
                let mut metal = 0.0_f32;
                for (i, partial) in METALLIC_PARTIAL_TABLE.iter().enumerate() {
                    let hz = base_hz * partial.ratio;
                    if hz < 0.46 * sr {
                        metal += self.oscs[i]
                            .next_sample(Waveform::Square, PolyBlepOsc::dt(hz, sr))
                            * self.metal_gains[i]
                            * self.metal_env[i];
                    }
                    self.metal_env[i] *= self.metal_decay[i];
                    if self.metal_env[i] < 1e-8 {
                        self.metal_env[i] = 0.0;
                    }
                }
                let noise = self.rng.next_f32_bipolar();
                // Soft strokes couple less noise into the plate; hard strokes open it up.
                let vel_noise_mix = noise_mix * (0.35 + 0.65 * self.velocity);
                let mixed = metal * (1.0 - vel_noise_mix) + noise * vel_noise_mix;
                let hp = self
                    .filter1
                    .process(mixed, hp_hz, 0.85, sr, SvfMode::HighPass);
                let bp = self.filter2.process(hp, bp_hz, 1.1, sr, SvfMode::BandPass);
                // Noise-excited metal body wash: bright high-passed noise whose level and
                // cutoff grow with velocity, sitting above the band-passed cymbal body.
                let wash_noise = self.rng.next_f32_bipolar();
                let wash_hz = (bp_hz * (0.65 + 0.35 * self.velocity))
                    .min(hp_hz * 1.8)
                    .max(1200.0);
                let wash = self
                    .filter3
                    .process(wash_noise, wash_hz, 0.7, sr, SvfMode::HighPass);
                let wash_gain = vel_noise_mix * (0.08 + 0.55 * self.velocity * self.velocity);
                let env = (-t / decay.max(0.025)).exp();
                let bell = if bell_mix > 0.01 {
                    let b1 = self
                        .bell_osc
                        .next_sample(Waveform::Sine, PolyBlepOsc::dt(base_hz, sr));
                    b1 * bell_mix * (-t / (decay * 0.9)).exp()
                } else {
                    0.0
                };
                if t > decay * 6.5 {
                    self.finished = true;
                }
                // The finite stick contact and radiation bandwidth keep the
                // hiss from starting with a full-band, single-sample step.
                let onset = (t / (0.0011 - 0.0006 * self.velocity)).min(1.0);
                let rise = onset * onset * (3.0 - 2.0 * onset);
                let plate = ((hp * 0.45 + bp * 0.85) + wash * wash_gain) * env + bell;
                let air_hz = 9800.0 + 6100.0 * self.velocity;
                self.metal_rolloff.process(
                    plate,
                    air_hz.min(sr * 0.42),
                    0.707,
                    sr,
                    SvfMode::LowPass,
                ) * rise
            }
            DrumModelKind::ModalDrum { gain, .. } => {
                let out = if let Some(ref mut m) = self.modal {
                    m.next_sample(
                        match self.model {
                            DrumModelKind::ModalDrum { base_hz, .. } => base_hz,
                            _ => 440.0,
                        },
                        sr,
                    ) * gain
                } else {
                    0.0
                };
                // A zero crossing (or cancellation of a closely spaced
                // pair of modes) does not mean a bell has stopped ringing.
                if out.abs() < 4e-5 {
                    self.quiet_samples += 1;
                } else {
                    self.quiet_samples = 0;
                }
                let fade = ((10.0 - t) / 0.05).clamp(0.0, 1.0);
                if (t > 0.15 && self.quiet_samples as f32 >= 0.075 * sr) || fade == 0.0 {
                    self.finished = true;
                }
                out * fade
            }
            DrumModelKind::ShakerScrape {
                hp_hz,
                bp_hz,
                q,
                duration,
                ratchet_hz,
                attack_ramp,
            } => {
                let raw = self.rng.next_f32_bipolar();
                let hp = self
                    .filter1
                    .process(raw, hp_hz, 0.75, sr, SvfMode::HighPass);
                let bp = self.filter2.process(hp, bp_hz, q, sr, SvfMode::BandPass);
                let atk = (t / attack_ramp.max(0.002)).clamp(0.0, 1.0);
                let dec = (-t / duration.max(0.02)).exp();
                let mod_ratchet = if ratchet_hz > 1.0 {
                    let pulse = 0.5 + 0.5 * (t * TAU * ratchet_hz).sin();
                    pulse * pulse
                } else {
                    1.0
                };
                if t > duration * 6.0 {
                    self.finished = true;
                }
                bp * atk * dec * mod_ratchet * 1.35
            }
            DrumModelKind::Vibraslap {
                body_hz,
                rattle_hz,
                decay,
            } => {
                let rattle = 0.35 + 0.65 * (0.5 + 0.5 * (t * TAU * rattle_hz).sin());
                let wood_tone =
                    self.oscs[0].next_sample(Waveform::Triangle, PolyBlepOsc::dt(body_hz, sr));
                let noise = self.filter1.process(
                    self.rng.next_f32_bipolar(),
                    1650.0,
                    2.6,
                    sr,
                    SvfMode::BandPass,
                );
                let env = (-t / decay.max(0.08)).exp();
                if t > decay * 6.0 {
                    self.finished = true;
                }
                (wood_tone * 0.45 + noise * 0.95) * rattle * env
            }
            DrumModelKind::WhistleCuica {
                f_start,
                f_end,
                duration,
                vibrato_hz,
                breath,
            } => {
                let progress = (t / duration.max(0.05)).clamp(0.0, 1.0);
                let vib = (t * TAU * vibrato_hz).sin() * 0.015;
                let f = (f_start + (f_end - f_start) * progress) * (1.0 + vib);
                let tone = self.oscs[0].next_sample(Waveform::Sine, PolyBlepOsc::dt(f, sr));
                let air = self.filter1.process(
                    self.rng.next_f32_bipolar(),
                    f.clamp(400.0, 6000.0),
                    1.8,
                    sr,
                    SvfMode::BandPass,
                ) * breath;
                let env = if t < 0.012 {
                    t / 0.012
                } else if t < duration {
                    1.0 - 0.15 * progress
                } else {
                    0.85 * (-((t - duration) / 0.045)).exp()
                };
                if t > duration + 0.35 {
                    self.finished = true;
                }
                (tone + air) * env * 0.7
            }
        };

        s * self.velocity * self.gain * self.choke_gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|&s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    fn zero_crossing_rate(samples: &[f32]) -> f32 {
        let crossings = samples.windows(2).filter(|w| w[0] * w[1] < 0.0).count();
        crossings as f32 / samples.len().max(1) as f32
    }

    fn brightness(samples: &[f32]) -> f32 {
        let diff: Vec<f32> = samples.windows(2).map(|w| w[1] - w[0]).collect();
        rms(&diff) / rms(samples).max(1e-12)
    }

    fn test_cymbal_patch() -> DrumPatch {
        DrumPatch {
            note: 49,
            name_en: "Test Cymbal",
            name_ja: "テストシンバル",
            choke_group: 0,
            default_pan: 0.5,
            gain: 1.0,
            model: DrumModelKind::MetallicCymbal {
                base_hz: 365.0,
                hp_hz: 3800.0,
                bp_hz: 6800.0,
                decay: 0.35,
                noise_mix: 0.5,
                bell_mix: 0.1,
            },
        }
    }

    fn render_voice(voice: &mut DrumVoice, sr: f32, secs: f32) -> Vec<f32> {
        let n = (secs * sr) as usize;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let s = voice.render_sample(sr);
            assert!(s.is_finite(), "non-finite drum sample");
            out.push(s);
        }
        out
    }

    #[test]
    fn bells_survive_zero_crossings_and_still_respond_to_choke() {
        for sr in [16_000.0, 44_100.0, 48_000.0] {
            for note in [53, 81] {
                let mut bell = DrumVoice::new(crate::get_drum_patch(note), 96, sr, 2);
                let out = render_voice(&mut bell, sr, 0.85);
                let tail = rms(&out[(sr * 0.65) as usize..]);
                assert!(tail > 1e-4, "note {note} sr {sr} truncated {tail}");
                bell.choke();
                let tail = render_voice(&mut bell, sr, 0.02);
                assert!(bell.is_finished());
                assert_eq!(tail.last(), Some(&0.0));
            }
        }
    }

    #[test]
    fn metallic_partial_table_is_inharmonic_and_has_beating_pairs() {
        const { assert!(METALLIC_PARTIALS >= 12) };
        let mut pairs = 0usize;
        for i in 0..METALLIC_PARTIALS {
            let a = &METALLIC_PARTIAL_TABLE[i];
            assert!(a.ratio > 0.0 && a.amp > 0.0 && a.decay_scale > 0.0);
            if i > 0 {
                assert!(
                    a.ratio > METALLIC_PARTIAL_TABLE[i - 1].ratio,
                    "partial ratios should be sorted"
                );
            }
            for b in &METALLIC_PARTIAL_TABLE[i + 1..] {
                if (a.ratio - b.ratio).abs() / a.ratio < 0.005 {
                    pairs += 1;
                }
            }
        }
        assert!(pairs >= 2, "expected >=2 close beating pairs, got {pairs}");
        // Non-integer inharmonic ratios, not a simple harmonic series.
        let inharmonic = METALLIC_PARTIAL_TABLE
            .iter()
            .filter(|p| (p.ratio - p.ratio.round()).abs() > 0.05)
            .count();
        assert!(inharmonic >= 10, "inharmonic partials={inharmonic}");
    }

    #[test]
    fn metallic_cymbal_is_finite_rich_and_decays() {
        let sr = 44100.0_f32;
        let patch = test_cymbal_patch();
        let mut voice = DrumVoice::new(&patch, 110, sr, 7);
        let signal = render_voice(&mut voice, sr, 0.8);
        let early = rms(&signal[..(0.15 * sr) as usize]);
        let late = rms(&signal[(0.6 * sr) as usize..]);
        let peak = signal.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(peak > 0.01, "metallic drum should be audible, peak={peak}");
        assert!(peak <= 1.0, "metallic drum clipped: peak={peak}");
        assert!(
            late < early * 0.5,
            "metallic drum should decay: early={early} late={late}"
        );

        let sine: Vec<f32> = (0..signal.len())
            .map(|i| 0.3 * (TAU * 440.0 * i as f32 / sr).sin())
            .collect();
        let metal_zcr = zero_crossing_rate(&signal);
        let sine_zcr = zero_crossing_rate(&sine);
        assert!(
            metal_zcr > sine_zcr * 2.5,
            "metallic drum should be spectrally much richer than a sine: metal_zcr={metal_zcr} sine_zcr={sine_zcr}"
        );
        assert!(
            brightness(&signal) > brightness(&sine) * 3.0,
            "metallic drum should carry high-band energy"
        );
    }

    #[test]
    fn metallic_cymbal_brightens_with_velocity() {
        let sr = 44100.0_f32;
        let patch = test_cymbal_patch();
        let render = |vel: u8| {
            let mut voice = DrumVoice::new(&patch, vel, sr, 7);
            render_voice(&mut voice, sr, 0.25)
        };
        let soft = render(35);
        let hard = render(120);
        assert!(rms(&soft) > 1e-4 && rms(&hard) > 1e-4);
        let soft_b = brightness(&soft);
        let hard_b = brightness(&hard);
        assert!(
            hard_b > soft_b * 1.1,
            "higher velocity should excite brighter metal partials/noise: soft={soft_b} hard={hard_b}"
        );
        assert!(
            zero_crossing_rate(&hard) > zero_crossing_rate(&soft),
            "higher velocity should raise metallic zero-crossing rate"
        );
    }
}
