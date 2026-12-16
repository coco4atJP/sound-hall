use std::f32::consts::{PI, SQRT_2};

use crate::dsp::envelope::{Adsr, AdsrParams, HumanVibrato, Lfo};
use crate::dsp::filter::{FormantBank, OnePoleLp, StereoSvf, SvfFilter, SvfMode};
use crate::dsp::math::{equal_power_pan, flush_denormal, midi_to_hz, soft_limit, Rng};
use crate::dsp::modal::ModalBank;
use crate::dsp::oscillator::{PolyBlepOsc, Waveform};
use crate::dsp::radiator::BodyKind;
use crate::dsp::waveguide::{BowedStringModel, PluckedStringModel, WindBoreModel};
use crate::piano::{NoteParams, PianoNote, PianoVoicing};

use super::patch::{
    BowedParams, FmAlgorithm, FmParams, ModalParams, OrganParams, PluckedParams, PresetMetadata,
    SubParams, SynthEngineKind, WindParams,
};

const DRAWBAR_RATIOS: [f32; 9] = [0.5, 1.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];

/// Per-engine raw output trim keeping ~90 % of presets inside the voice limiter's linear
/// range (|x| < 0.75) even at velocity 127, so loud notes keep their dynamics and timbre
/// instead of being flattened by saturation. Preset `gain` restores the loudness.
fn raw_output_trim(patch: &SynthEngineKind) -> f32 {
    match patch {
        SynthEngineKind::HammeredString(_) => 1.0,
        SynthEngineKind::PluckedString(_) => 1.0,
        SynthEngineKind::ModalPercussion(_) => 0.42,
        SynthEngineKind::Fm4Op(_) => 0.8,
        SynthEngineKind::AdditiveOrgan(_) => 0.5,
        SynthEngineKind::FormantSubtractive(_) => 0.2,
        SynthEngineKind::BowedString(_) => 0.85,
        SynthEngineKind::WindBore(_) => 0.73,
    }
}

/// Velocity at which presets are loudness-calibrated (MIDI 100).
pub(crate) const VELOCITY_REF: f32 = 100.0 / 127.0;

/// Extra velocity→gain exponent per engine, on top of each model's own physical velocity
/// response, so that pp→ff spans a musical range (~19–20 dB struck/plucked, ~14–15 dB
/// bowed/blown, ~9 dB organ) instead of the flat 4–6 dB the sustained models give alone.
fn velocity_exponent(patch: &SynthEngineKind) -> f32 {
    match patch {
        // The piano model is physical: hammer speed sets loudness and tone.
        SynthEngineKind::HammeredString(_) => 0.0,
        SynthEngineKind::PluckedString(_) => 0.38,
        SynthEngineKind::ModalPercussion(_) => 0.58,
        SynthEngineKind::Fm4Op(_) => 0.22,
        SynthEngineKind::AdditiveOrgan(_) => 0.30,
        SynthEngineKind::FormantSubtractive(_) => 0.67,
        SynthEngineKind::BowedString(_) => 0.80,
        SynthEngineKind::WindBore(_) => 0.74,
    }
}

/// Maximum number of players in one wind section.
const MAX_WIND_SECTION_VOICES: usize = 8;
/// Time between the first and last entrance of a wind section (seconds).
const WIND_SECTION_ONSET_SPREAD_SEC: f32 = 0.018;
/// Fade-in time of each section player after its staggered entrance (seconds).
const WIND_SECTION_ONSET_FADE_SEC: f32 = 0.012;

/// One player of a wind section: own bore model, tuning, vibrato and stage position.
struct WindSectionPlayer {
    model: Box<WindBoreModel>,
    vibrato: HumanVibrato,
    detune: f32,
    onset_samples: f32,
    elapsed_samples: f32,
    gain_l: f32,
    gain_r: f32,
}

enum WindSource {
    Solo(Box<WindBoreModel>),
    Section(Vec<WindSectionPlayer>),
}

enum EngineRuntime {
    Plucked {
        params: PluckedParams,
        primary: Box<PluckedStringModel>,
        secondary: Option<Box<PluckedStringModel>>,
        cab_lp: SvfFilter,
        env_hold_level: f32,
        released: bool,
        release_timer: f32,
    },
    Hammered {
        note: Box<PianoNote>,
        pan: f32,
    },
    Bowed {
        params: BowedParams,
        model: Box<BowedStringModel>,
        adsr: Adsr,
        trem_lfo: PolyBlepOsc,
    },
    Wind {
        params: WindParams,
        source: WindSource,
        drone: Option<Box<WindBoreModel>>,
        adsr: Adsr,
        vib_lfo: Lfo,
    },
    Modal {
        params: ModalParams,
        bank: Box<ModalBank>,
        adsr: Adsr,
        elapsed: f32,
        re_struck: bool,
        /// Continuous time the output has stayed below the silence threshold.
        /// Lifetime detection must not fire on a single sample: an ordinary
        /// zero crossing of a still-audible decay would end the note early
        /// (the Rhodes regression from PR #21 review).
        quiet_time: f32,
    },
    Fm {
        params: FmParams,
        oscs: [PolyBlepOsc; 4],
        op_envs: [f32; 4],
        op3_prev: f32,
        adsr: Adsr,
        vib_lfo: Lfo,
    },
    Organ {
        params: OrganParams,
        oscs: [PolyBlepOsc; 9],
        perc_osc: PolyBlepOsc,
        perc_env: f32,
        click_rng: Rng,
        click_lp: OnePoleLp,
        click_remaining: usize,
        rotary_lfo: PolyBlepOsc,
        adsr: Adsr,
    },
    Sub {
        params: SubParams,
        unison_oscs: Vec<PolyBlepOsc>,
        osc2: PolyBlepOsc,
        sub_osc: PolyBlepOsc,
        noise_rng: Rng,
        filter: StereoSvf,
        formants: Option<(FormantBank, FormantBank)>,
        lfo: PolyBlepOsc,
        adsr: Adsr,
        filter_env: f32,
        pitch_env: f32,
    },
}

/// The radiating body of acoustic string instruments and how much of the sound goes
/// through it. Electric instruments (pickups, no body) and non-string engines have none.
fn body_kind(preset: &PresetMetadata) -> Option<(BodyKind, f32)> {
    use BodyKind::*;
    match (preset.patch, preset.bank, preset.program) {
        (SynthEngineKind::BowedString(_), 1, _) => Some((Skin, 0.7)),
        (SynthEngineKind::BowedString(p), _, _) => Some((Bowed(p.body_scale), 0.9)),
        (SynthEngineKind::PluckedString(_), 0, prog) => match prog {
            6 => Some((Board(1.0), 0.85)),
            15 => Some((Board(0.8), 0.85)),
            24 => Some((Guitar(1.0), 0.85)),
            25 => Some((Guitar(1.15), 0.85)),
            32 => Some((Guitar(1.6), 0.8)),
            45 => Some((Bowed(0.8), 0.85)),
            46 => Some((Board(1.3), 0.85)),
            104..=106 => Some((Skin, 0.7)),
            107 => Some((Board(1.0), 0.85)),
            _ => None,
        },
        (SynthEngineKind::PluckedString(_), 1, prog) => match prog {
            0 => Some((Guitar(1.0), 0.85)),
            1 => Some((Board(1.4), 0.85)),
            2 => Some((Skin, 0.7)),
            3 => Some((Board(0.6), 0.85)),
            4 => Some((Board(1.1), 0.85)),
            _ => None,
        },
        (SynthEngineKind::PluckedString(_), 2, prog) => match prog {
            20 => Some((Bowed(0.37), 0.85)), // Cello Pizzicato
            21 => Some((Bowed(0.22), 0.85)), // Contrabass Pizzicato
            _ => None,
        },
        (SynthEngineKind::PluckedString(_), 3, prog) => match prog {
            5 => Some((Guitar(1.1), 0.55)), // Hollowbody Jazz Guitar (semi-acoustic)
            6 => Some((Guitar(1.15), 0.88)), // Gypsy Jazz Guitar (Selmer-Maccaferri)
            7 => Some((Guitar(1.0), 0.85)), // Bossa Nova Nylon Guitar
            8 => Some((Bowed(0.24), 0.82)), // Walking Upright Bass
            9 => Some((Bowed(0.24), 0.75)), // Slap Upright Bass
            _ => None,
        },
        _ => None,
    }
}

/// Active polyphonic voice rendering one MIDI note.
pub struct Voice {
    pub channel: u8,
    pub note: u8,
    pub bank: u8,
    pub program: u8,
    pub velocity: f32,
    pub base_hz: f32,
    pub gain: f32,
    pub reverb_send: f32,
    pub chorus_send: f32,
    pub age: u64,
    pub sustained: bool,
    pub stealing: bool,
    /// Share of the output that drives the shared piano soundboard (0 for other
    /// instruments, which go straight to the mix).
    pub board_send: f32,
    /// Where along the bridge this key drives the soundboard (0 = bass end, 1 = treble end).
    pub board_pos: f32,
    /// Wooden (or skin) body that radiates this instrument, shared by the channel's voices.
    pub body: Option<BodyKind>,
    /// Share of the output that goes through the body's radiation field.
    pub body_send: f32,
    raw_trim: f32,
    steal_gain: f32,
    steal_time: f32,
    finished: bool,
    last_level: f32,
    runtime: EngineRuntime,
}

impl Voice {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channel: u8,
        note: u8,
        velocity_u8: u8,
        preset: &PresetMetadata,
        sr: f32,
        age: u64,
        reverb_override: f32,
        chorus_override: f32,
    ) -> Self {
        let velocity = (velocity_u8.max(1) as f32 / 127.0).clamp(0.02, 1.0);
        let base_hz = midi_to_hz(note as f32);
        let seed =
            age.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((note as u64) << 8) ^ (channel as u64);

        let runtime =
            match preset.patch {
                SynthEngineKind::PluckedString(p) => {
                    let effective_hz = if p.harmonic_bell {
                        base_hz * 2.0
                    } else {
                        base_hz
                    };
                    let rt60 = if p.palm_mute {
                        p.rt60.min(0.22)
                    } else {
                        p.rt60
                    };
                    // The voice seed already encodes age/note/channel; fold in the
                    // instrument identity so every string/voice gets a deterministic but
                    // distinct personality (tuning, damping, beating, contact evolution).
                    let string_seed =
                        seed ^ ((preset.bank as u64) << 40) ^ ((preset.program as u64) << 32);
                    let primary = PluckedStringModel::new(
                        effective_hz,
                        sr,
                        velocity,
                        p.pick_pos,
                        p.brightness,
                        rt60,
                        p.release_damping,
                        p.stiffness,
                        p.buzz,
                        p.body_specs,
                        p.body_dry,
                        p.body_wet,
                        string_seed,
                    );
                    let secondary = if p.octave_double {
                        Some(Box::new(PluckedStringModel::new(
                            effective_hz * 2.0,
                            sr,
                            velocity * 0.85,
                            p.pick_pos * 1.1,
                            (p.brightness + 0.08).min(0.98),
                            rt60 * 0.85,
                            p.release_damping,
                            p.stiffness,
                            0.0,
                            p.body_specs,
                            p.body_dry,
                            p.body_wet,
                            string_seed ^ 0x5555_AAAA,
                        )))
                    } else if p.harmonic_bell {
                        // Add gentle fundamental anchor under harmonic bell chime
                        Some(Box::new(PluckedStringModel::new(
                            base_hz,
                            sr,
                            velocity * 0.55,
                            0.5,
                            p.brightness * 0.6,
                            rt60 * 0.7,
                            p.release_damping,
                            p.stiffness,
                            0.0,
                            p.body_specs,
                            p.body_dry,
                            p.body_wet,
                            string_seed ^ 0x3333_7777,
                        )))
                    } else {
                        None
                    };
                    EngineRuntime::Plucked {
                        params: p,
                        primary: Box::new(primary),
                        secondary,
                        cab_lp: SvfFilter::new(),
                        env_hold_level: 1.0,
                        released: false,
                        release_timer: 0.0,
                    }
                }
                SynthEngineKind::HammeredString(p) => {
                    let voicing = PianoVoicing::from_params(&p);
                    let params = NoteParams::new(note, velocity, &voicing, sr);
                    let pan = params.pan;
                    EngineRuntime::Hammered {
                        note: Box::new(PianoNote::new(params, sr)),
                        pan,
                    }
                }
                SynthEngineKind::BowedString(p) => {
                    let mut adsr = Adsr::new(p.adsr);
                    adsr.trigger();
                    EngineRuntime::Bowed {
                        params: p,
                        model: Box::new(BowedStringModel::new(
                            sr,
                            p.bow_pressure,
                            p.brightness,
                            p.rosin_noise,
                            p.ensemble_detune,
                            p.body_scale,
                            p.vibrato_rate,
                            seed,
                        )),
                        adsr,
                        trem_lfo: PolyBlepOsc::new(seed ^ 0x9999),
                    }
                }
                SynthEngineKind::WindBore(p) => {
                    let mut adsr = Adsr::new(p.adsr);
                    adsr.trigger();
                    let drone = if p.drone_fifth {
                        Some(Box::new(WindBoreModel::new(
                            p.wind_type,
                            sr,
                            false,
                            p.breath_noise * 0.3,
                            p.brightness * 0.75,
                            0.0,
                            0.02,
                            p.formant,
                            p.formant_mix,
                            p.voicing,
                            seed ^ 0xD00D,
                        )))
                    } else {
                        None
                    };
                    let section_count = (p.section_voices as usize).min(MAX_WIND_SECTION_VOICES);
                    let source = if section_count > 1 {
                        let mut rng = Rng::new(seed ^ 0x5EC7_10AA);
                        let spread_cents = p.section_detune_cents.max(0.0);
                        let mut players = Vec::with_capacity(section_count);
                        for i in 0..section_count {
                            // Symmetric stage position from left (-1) to right (+1).
                            let pos = i as f32 / (section_count - 1) as f32 * 2.0 - 1.0;
                            // Symmetric pitch spread across the section with a little jitter.
                            let jitter = 0.85 + 0.30 * rng.next_f32_unipolar();
                            let cents = pos * 0.5 * spread_cents * jitter;
                            // Staggered entrances: players do not start in perfect phase or
                            // timing, so the section blooms instead of clicking in unison.
                            let onset_ms = if i == 0 {
                                0.0
                            } else {
                                (i as f32 / (section_count - 1) as f32)
                                    * WIND_SECTION_ONSET_SPREAD_SEC
                                    * 1000.0
                                    + 1.5 * rng.next_f32_unipolar()
                            };
                            // Equal-power placement across the stage, scaled so a centre
                            // player has unity gain on both channels.
                            let pan = 0.5 + pos * 0.35;
                            let (pl, pr) = equal_power_pan(pan);
                            let vib_rate = p.vibrato_rate * (0.94 + 0.12 * rng.next_f32_unipolar());
                            players.push(WindSectionPlayer {
                                model: Box::new(WindBoreModel::new(
                                    p.wind_type,
                                    sr,
                                    p.cylindrical_odd,
                                    p.breath_noise,
                                    p.brightness,
                                    p.scoop_cents,
                                    p.scoop_time,
                                    p.formant,
                                    p.formant_mix,
                                    p.voicing,
                                    seed ^ ((i as u64 + 1) * 0x2545_F491),
                                )),
                                vibrato: HumanVibrato::new(
                                    vib_rate,
                                    0.14,
                                    0.22,
                                    seed ^ ((i as u64 + 1) * 0x9E37_79B9),
                                ),
                                detune: 2.0_f32.powf(cents / 1200.0),
                                onset_samples: onset_ms.max(0.0) * 0.001 * sr,
                                elapsed_samples: 0.0,
                                gain_l: pl * SQRT_2,
                                gain_r: pr * SQRT_2,
                            });
                        }
                        WindSource::Section(players)
                    } else {
                        WindSource::Solo(Box::new(WindBoreModel::new(
                            p.wind_type,
                            sr,
                            p.cylindrical_odd,
                            p.breath_noise,
                            p.brightness,
                            p.scoop_cents,
                            p.scoop_time,
                            p.formant,
                            p.formant_mix,
                            p.voicing,
                            seed,
                        )))
                    };
                    EngineRuntime::Wind {
                        params: p,
                        source,
                        drone,
                        adsr,
                        vib_lfo: Lfo::new(p.vibrato_rate, 0.14, 0.22),
                    }
                }
                SynthEngineKind::ModalPercussion(p) => {
                    let mut adsr =
                        Adsr::new(AdsrParams::new(0.0005, 0.01, 1.0, p.release_time.max(0.04)));
                    adsr.trigger();
                    EngineRuntime::Modal {
                        params: p,
                        bank: Box::new(ModalBank::new_with_strike(
                            p.modes,
                            base_hz,
                            sr,
                            velocity,
                            p.strike_position,
                            p.mallet_hardness,
                            p.noise_amt,
                            p.tremolo_hz,
                            p.tremolo_depth,
                            seed,
                        )),
                        adsr,
                        elapsed: 0.0,
                        re_struck: false,
                        quiet_time: 0.0,
                    }
                }
                SynthEngineKind::Fm4Op(p) => {
                    let mut adsr = Adsr::new(p.adsr);
                    adsr.trigger();
                    EngineRuntime::Fm {
                        params: p,
                        oscs: [
                            PolyBlepOsc::new(seed),
                            PolyBlepOsc::new(seed ^ 11),
                            PolyBlepOsc::new(seed ^ 22),
                            PolyBlepOsc::new(seed ^ 33),
                        ],
                        op_envs: [1.0; 4],
                        op3_prev: 0.0,
                        adsr,
                        vib_lfo: Lfo::new(p.vibrato_rate, 0.15, 0.2),
                    }
                }
                SynthEngineKind::AdditiveOrgan(p) => {
                    let mut adsr = Adsr::new(p.adsr);
                    adsr.trigger();
                    let mut rng = Rng::new(seed);
                    let mut oscs = core::array::from_fn(|i| {
                        let phase = rng.next_f32_unipolar() * 0.03; // Slight random phase avoids spike
                        PolyBlepOsc::new(seed ^ (i as u64 + 7)).with_phase(phase)
                    });
                    let _ = &mut oscs;
                    let click_remaining = ((0.003 * sr).round() as usize).max(8);
                    EngineRuntime::Organ {
                        params: p,
                        oscs,
                        perc_osc: PolyBlepOsc::new(seed ^ 0x4444),
                        perc_env: if p.percussion_level > 0.0 { 1.0 } else { 0.0 },
                        click_rng: Rng::new(seed ^ 0x7777),
                        click_lp: OnePoleLp::new(),
                        click_remaining,
                        rotary_lfo: PolyBlepOsc::new(seed ^ 0x8888),
                        adsr,
                    }
                }
                SynthEngineKind::FormantSubtractive(p) => {
                    let mut adsr = Adsr::new(p.adsr);
                    adsr.trigger();
                    let count = p.unison_voices.clamp(1, 5) as usize;
                    let mut rng = Rng::new(seed);
                    let unison_oscs =
                        (0..count)
                            .map(|i| {
                                PolyBlepOsc::new(seed ^ ((i as u64 + 1) * 19))
                                    .with_phase(if i == 0 { 0.0 } else { rng.next_f32_unipolar() })
                            })
                            .collect();
                    let formants = p
                        .formant
                        .map(|fp| (FormantBank::new(fp, sr), FormantBank::new(fp, sr)));
                    EngineRuntime::Sub {
                        params: p,
                        unison_oscs,
                        osc2: PolyBlepOsc::new(seed ^ 0xCAFE),
                        sub_osc: PolyBlepOsc::new(seed ^ 0xBABE),
                        noise_rng: Rng::new(seed ^ 0xDEAD),
                        filter: StereoSvf::new(),
                        formants,
                        lfo: PolyBlepOsc::new(seed ^ 0xFACE),
                        adsr,
                        filter_env: 1.0,
                        pitch_env: 1.0,
                    }
                }
            };

        let vel_gain = (velocity / VELOCITY_REF).powf(velocity_exponent(&preset.patch));
        Self {
            channel,
            note,
            bank: preset.bank,
            program: preset.program,
            velocity,
            base_hz,
            gain: preset.gain * vel_gain,
            reverb_send: (preset.default_reverb * 0.7 + reverb_override * 0.3).clamp(0.0, 1.0),
            chorus_send: if preset.patch.is_physical_modeling() {
                chorus_override.clamp(0.0, 1.0)
            } else {
                preset.default_chorus.max(chorus_override).clamp(0.0, 1.0)
            },
            age,
            sustained: false,
            stealing: false,
            board_send: match preset.patch {
                SynthEngineKind::HammeredString(p) => p.soundboard.clamp(0.0, 1.0),
                _ => 0.0,
            },
            board_pos: ((note as f32 - 21.0) / 87.0).clamp(0.0, 1.0),
            body: body_kind(preset).map(|b| b.0),
            body_send: body_kind(preset).map_or(0.0, |b| b.1),
            raw_trim: raw_output_trim(&preset.patch),
            steal_gain: 1.0,
            steal_time: 0.005,
            finished: false,
            last_level: 1.0,
            runtime,
        }
    }

    pub fn release(&mut self) {
        self.sustained = false;
        match &mut self.runtime {
            EngineRuntime::Plucked {
                primary,
                secondary,
                released,
                release_timer,
                ..
            } => {
                if !*released {
                    *released = true;
                    *release_timer = 0.0;
                    primary.release();
                    if let Some(sec) = secondary {
                        sec.release();
                    }
                }
            }
            EngineRuntime::Hammered { note, .. } => note.release(),
            EngineRuntime::Bowed { adsr, .. }
            | EngineRuntime::Wind { adsr, .. }
            | EngineRuntime::Modal { adsr, .. }
            | EngineRuntime::Fm { adsr, .. }
            | EngineRuntime::Organ { adsr, .. }
            | EngineRuntime::Sub { adsr, .. } => {
                adsr.release();
            }
        }
    }

    /// Whether this voice is a piano key (which is re-struck rather than replaced).
    pub fn is_piano(&self) -> bool {
        matches!(self.runtime, EngineRuntime::Hammered { .. })
    }

    /// The same piano key is struck again while its strings still ring: the hammer hits the
    /// moving strings and the dampers lift again.
    pub fn restrike(&mut self, velocity_u8: u8) {
        if let EngineRuntime::Hammered { note, .. } = &mut self.runtime {
            let velocity = (velocity_u8.max(1) as f32 / 127.0).clamp(0.02, 1.0);
            note.restrike(velocity);
            self.velocity = velocity;
            self.sustained = false;
            self.finished = false;
        }
    }

    /// The same key is struck again on a non-piano voice: click-free 5 ms steal.
    pub fn retrigger(&mut self) {
        self.force_steal();
    }

    pub fn force_steal(&mut self) {
        self.stealing = true;
        self.sustained = false;
        match &mut self.runtime {
            EngineRuntime::Plucked { .. } | EngineRuntime::Hammered { .. } => {}
            EngineRuntime::Bowed { adsr, .. }
            | EngineRuntime::Wind { adsr, .. }
            | EngineRuntime::Modal { adsr, .. }
            | EngineRuntime::Fm { adsr, .. }
            | EngineRuntime::Organ { adsr, .. }
            | EngineRuntime::Sub { adsr, .. } => {
                adsr.force_quick_release();
            }
        }
    }

    #[inline]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    #[inline]
    pub fn is_releasing(&self) -> bool {
        if self.stealing {
            return true;
        }
        match &self.runtime {
            EngineRuntime::Plucked { released, .. } => *released,
            EngineRuntime::Hammered { note, .. } => note.is_released(),
            EngineRuntime::Bowed { adsr, .. }
            | EngineRuntime::Wind { adsr, .. }
            | EngineRuntime::Modal { adsr, .. }
            | EngineRuntime::Fm { adsr, .. }
            | EngineRuntime::Organ { adsr, .. }
            | EngineRuntime::Sub { adsr, .. } => adsr.is_releasing(),
        }
    }

    #[inline]
    pub fn estimated_level(&self) -> f32 {
        self.last_level
    }

    /// Renders one stereo sample `(left, right)` for this voice.
    #[inline]
    pub fn render_sample(
        &mut self,
        sr: f32,
        pitch_bend_ratio: f32,
        mod_wheel: f32,
        expression: f32,
    ) -> (f32, f32) {
        if self.finished {
            return (0.0, 0.0);
        }

        if self.stealing {
            self.steal_gain -= 1.0 / (self.steal_time * sr.max(8000.0));
            if self.steal_gain <= 0.0 {
                self.finished = true;
                return (0.0, 0.0);
            }
        }

        let freq = (self.base_hz * pitch_bend_ratio).clamp(16.0, 0.44 * sr);
        let vel = self.velocity;

        let (mut out_l, mut out_r) = match &mut self.runtime {
            EngineRuntime::Plucked {
                params,
                primary,
                secondary,
                cab_lp,
                env_hold_level,
                released,
                release_timer,
            } => {
                let effective_hz = if params.harmonic_bell {
                    freq * 2.0
                } else {
                    freq
                };
                let mut s = primary.next_sample(effective_hz, sr);
                if let Some(sec) = secondary {
                    let sec_hz = if params.harmonic_bell {
                        freq
                    } else {
                        effective_hz * 2.0
                    };
                    s = s * 0.72 + sec.next_sample(sec_hz, sr) * 0.36;
                }
                if params.distortion > 0.01 {
                    let drive = 1.0 + params.distortion * 11.0;
                    s = (s * drive).tanh() * 0.65;
                    s = cab_lp.process(s, 3600.0, 0.75, sr, SvfMode::LowPass);
                }
                if *released {
                    *release_timer += 1.0 / sr;
                    let damp_sec = (params.release_damping * 4.5).max(0.06);
                    let fade = (1.0 - *release_timer / damp_sec).clamp(0.0, 1.0);
                    *env_hold_level = fade * fade;
                    if fade <= 0.0 || (*release_timer > 0.04 && s.abs() < 1e-4) {
                        self.finished = true;
                    }
                    s *= *env_hold_level;
                } else {
                    *release_timer += 1.0 / sr;
                    if *release_timer > (params.rt60 * 1.4).max(1.2) && s.abs() < 2e-4 {
                        self.finished = true;
                    }
                }
                (s, s)
            }
            EngineRuntime::Hammered { note, pan } => {
                let y = note.tick(pitch_bend_ratio);
                if note.is_finished() {
                    self.finished = true;
                }
                (y * (1.0 - *pan), y * (1.0 + *pan))
            }
            EngineRuntime::Bowed {
                params,
                model,
                adsr,
                trem_lfo,
            } => {
                let env = adsr.next(sr);
                if adsr.is_finished() {
                    self.finished = true;
                }
                let depth = params.vibrato_depth_cents + mod_wheel * 28.0;
                let (mut l, mut r) = model.next_sample(freq, sr, env, vel, depth);
                l *= env;
                r *= env;
                if params.tremolo_hz > 0.5 {
                    let dt_t = PolyBlepOsc::dt(params.tremolo_hz, sr);
                    let trem = 0.68 + 0.32 * trem_lfo.next_sample(Waveform::Sine, dt_t);
                    l *= trem;
                    r *= trem;
                }
                (l, r)
            }
            EngineRuntime::Wind {
                params,
                source,
                drone,
                adsr,
                vib_lfo,
            } => {
                let env = adsr.next(sr);
                if adsr.is_finished() {
                    self.finished = true;
                }
                match source {
                    WindSource::Solo(model) => {
                        let vib_cents =
                            vib_lfo.next_sine(sr) * (params.vibrato_depth_cents + mod_wheel * 24.0);
                        let f = freq * 2.0_f32.powf(vib_cents / 1200.0);
                        let mut s = model.next_sample(f, sr, env, vel) * env;
                        if let Some(d) = drone {
                            // Bagpipe octave-below / fifth drone
                            let drone_hz = (midi_to_hz(48.0)).min(f * 0.5).max(55.0);
                            let d_out = d.next_sample(drone_hz, sr, env * 0.65, 0.7);
                            s = s * 0.78 + d_out * 0.35 * env;
                        }
                        (s, s)
                    }
                    WindSource::Section(players) => {
                        let depth = params.vibrato_depth_cents + mod_wheel * 24.0;
                        let fade_samples = WIND_SECTION_ONSET_FADE_SEC * sr.max(8000.0);
                        let norm = 1.0 / (players.len() as f32).sqrt();
                        let mut sum_l = 0.0_f32;
                        let mut sum_r = 0.0_f32;
                        for player in players.iter_mut() {
                            player.elapsed_samples += 1.0;
                            let gate = ((player.elapsed_samples - player.onset_samples)
                                / fade_samples)
                                .clamp(0.0, 1.0);
                            if gate <= 0.0 {
                                continue;
                            }
                            let vib_cents = player.vibrato.next(sr) * depth;
                            let f = freq * player.detune * 2.0_f32.powf(vib_cents / 1200.0);
                            let player_env = env * gate;
                            let s = player.model.next_sample(f, sr, player_env, vel) * player_env;
                            sum_l += s * player.gain_l;
                            sum_r += s * player.gain_r;
                        }
                        (sum_l * norm, sum_r * norm)
                    }
                }
            }
            EngineRuntime::Modal {
                params,
                bank,
                adsr,
                elapsed,
                re_struck,
                quiet_time,
            } => {
                let dt = 1.0 / sr;
                *elapsed += dt;
                if params.re_strike_delay > 0.005
                    && !*re_struck
                    && *elapsed >= params.re_strike_delay
                {
                    *re_struck = true;
                    bank.re_excite(vel * 0.72);
                }
                let env = adsr.next(sr);
                let s = bank.next_sample(freq, sr) * env;
                // End only on sustained silence, never on one sample: a
                // zero crossing of a still-audible decay (e.g. a held
                // Rhodes note past 2.5 s) must not terminate the voice.
                // 75 ms below threshold outlasts any zero-crossing dip,
                // even for the lowest modal pitches.
                if adsr.is_finished() {
                    // An ADSR that finished this sample is Idle, not Release.
                    self.finished = true;
                } else if *elapsed > 0.25
                    && (adsr.is_releasing()
                        || (*elapsed > 2.5 && *elapsed >= params.re_strike_delay))
                {
                    if s.abs() < 6e-5 {
                        *quiet_time += dt;
                    } else {
                        *quiet_time = 0.0;
                    }
                    if *quiet_time >= 0.075 {
                        self.finished = true;
                    }
                } else {
                    *quiet_time = 0.0;
                }
                (s, s)
            }
            EngineRuntime::Fm {
                params,
                oscs,
                op_envs,
                op3_prev,
                adsr,
                vib_lfo,
            } => {
                let master_env = adsr.next(sr);
                if adsr.is_finished() {
                    self.finished = true;
                }
                let vib_cents =
                    vib_lfo.next_sine(sr) * (params.vibrato_depth_cents + mod_wheel * 25.0);
                let f_note = freq * 2.0_f32.powf(vib_cents / 1200.0);

                let dt_sec = 1.0 / sr;
                let mut op_vals = [0.0_f32; 4];
                for i in 0..4 {
                    let op = &params.ops[i];
                    let coeff = (-4.5 * dt_sec / op.decay.max(0.01)).exp();
                    op_envs[i] = op.sustain + (op_envs[i] - op.sustain) * coeff;
                    let vel_scale = 1.0 - op.vel_sens + op.vel_sens * vel;
                    op_vals[i] = op.level * op_envs[i] * vel_scale;
                }

                let op_dt = |i: usize| -> f32 {
                    let op = &params.ops[i];
                    let hz = if op.fixed_hz > 0.0 {
                        op.fixed_hz
                    } else {
                        f_note * op.ratio * 2.0_f32.powf(op.detune_cents / 1200.0)
                    };
                    PolyBlepOsc::dt(hz, sr)
                };

                let y3 = oscs[3].next_sample_pm(
                    Waveform::Sine,
                    op_dt(3),
                    *op3_prev * params.feedback * PI,
                ) * op_vals[3];
                *op3_prev = flush_denormal(y3);

                let s = match params.algorithm {
                    FmAlgorithm::Stack4 => {
                        let y2 =
                            oscs[2].next_sample_pm(Waveform::Sine, op_dt(2), y3 * PI) * op_vals[2];
                        let y1 =
                            oscs[1].next_sample_pm(Waveform::Sine, op_dt(1), y2 * PI) * op_vals[1];
                        oscs[0].next_sample_pm(Waveform::Sine, op_dt(0), y1 * PI) * op_vals[0]
                    }
                    FmAlgorithm::Dual2x2 => {
                        let y2 =
                            oscs[2].next_sample_pm(Waveform::Sine, op_dt(2), y3 * PI) * op_vals[2];
                        let y1 = oscs[1].next_sample(Waveform::Sine, op_dt(1)) * op_vals[1];
                        let y0 =
                            oscs[0].next_sample_pm(Waveform::Sine, op_dt(0), y1 * PI) * op_vals[0];
                        (y2 + y0) * 0.6
                    }
                    FmAlgorithm::ThreeToOne => {
                        let y2 = oscs[2].next_sample(Waveform::Sine, op_dt(2)) * op_vals[2];
                        let y1 = oscs[1].next_sample(Waveform::Sine, op_dt(1)) * op_vals[1];
                        oscs[0].next_sample_pm(Waveform::Sine, op_dt(0), (y3 + y2 + y1) * PI)
                            * op_vals[0]
                    }
                    FmAlgorithm::Parallel => {
                        let y2 = oscs[2].next_sample(Waveform::Sine, op_dt(2)) * op_vals[2];
                        let y1 = oscs[1].next_sample(Waveform::Sine, op_dt(1)) * op_vals[1];
                        let y0 = oscs[0].next_sample(Waveform::Sine, op_dt(0)) * op_vals[0];
                        (y3 + y2 + y1 + y0) * 0.42
                    }
                };

                let out = s * master_env * vel;
                (out, out)
            }
            EngineRuntime::Organ {
                params,
                oscs,
                perc_osc,
                perc_env,
                click_rng,
                click_lp,
                click_remaining,
                rotary_lfo,
                adsr,
            } => {
                let env = adsr.next(sr);
                if adsr.is_finished() {
                    self.finished = true;
                }
                let mut sum = 0.0_f32;
                let mut weight_sum = 0.0_f32;
                for i in 0..9 {
                    let level = params.drawbars[i];
                    if level > 0.001 {
                        let h_hz = freq * DRAWBAR_RATIOS[i];
                        if h_hz < 0.45 * sr {
                            let dt = PolyBlepOsc::dt(h_hz, sr);
                            sum += oscs[i].next_sample(Waveform::Sine, dt) * level;
                            weight_sum += level;
                        }
                    }
                }
                if weight_sum > 1e-4 {
                    sum /= weight_sum.sqrt().max(1.0);
                }

                // 2nd or 3rd harmonic percussion transient
                if *perc_env > 0.001 && params.percussion_level > 0.001 {
                    let dt_p = PolyBlepOsc::dt(freq * params.percussion_harmonic, sr);
                    sum += perc_osc.next_sample(Waveform::Sine, dt_p)
                        * (*perc_env)
                        * params.percussion_level;
                    *perc_env *= (-1.0 / (0.095 * sr)).exp();
                }

                // Key click transient
                if *click_remaining > 0 && params.key_click > 0.001 {
                    let n = click_rng.next_f32_bipolar();
                    let c = click_lp.process_cutoff(n, 3200.0, sr);
                    sum += c * params.key_click * 0.45;
                    *click_remaining -= 1;
                }

                // Accordion / Harmonica / Pipe breathiness
                if params.breathiness > 0.001 {
                    let n = click_rng.next_pink();
                    sum += n * params.breathiness * 0.14;
                }

                if params.overdrive > 0.01 {
                    let drv = 1.0 + params.overdrive * 3.5;
                    sum = (sum * drv).tanh() * 0.85;
                }

                let base = sum * env * (0.4 + 0.6 * vel);
                // Rotary Leslie stereo effect
                if params.rotary_speed > 0.05 && params.rotary_depth > 0.005 {
                    let speed = params.rotary_speed + mod_wheel * 4.5;
                    let dt_r = PolyBlepOsc::dt(speed, sr);
                    let r_sin = rotary_lfo.next_sample(Waveform::Sine, dt_r);
                    let mod_l = 1.0 - params.rotary_depth * 0.35 * (0.5 + 0.5 * r_sin);
                    let mod_r = 1.0 - params.rotary_depth * 0.35 * (0.5 - 0.5 * r_sin);
                    (base * mod_l, base * mod_r)
                } else {
                    (base, base)
                }
            }
            EngineRuntime::Sub {
                params,
                unison_oscs,
                osc2,
                sub_osc,
                noise_rng,
                filter,
                formants,
                lfo,
                adsr,
                filter_env,
                pitch_env,
            } => {
                let env = adsr.next(sr);
                if adsr.is_finished() {
                    self.finished = true;
                }
                let dt_sec = 1.0 / sr;
                *filter_env *= (-4.5 * dt_sec / params.filter_env_decay.max(0.015)).exp();
                *pitch_env *= (-4.5 * dt_sec / params.pitch_env_decay.max(0.01)).exp();

                let dt_lfo = PolyBlepOsc::dt(params.lfo_rate, sr);
                let lfo_val = lfo.next_sample(Waveform::Sine, dt_lfo);
                let pitch_mod_semi = params.pitch_env_semitones * (*pitch_env)
                    + (lfo_val * (params.lfo_depth_cents + mod_wheel * 28.0)) / 100.0;
                let note_hz = (freq * 2.0_f32.powf(pitch_mod_semi / 12.0)).clamp(16.0, 0.45 * sr);

                let count = unison_oscs.len();
                let mut sum_l = 0.0_f32;
                let mut sum_r = 0.0_f32;
                for (i, uosc) in unison_oscs.iter_mut().enumerate() {
                    let norm_idx = if count > 1 {
                        (i as f32 / (count - 1) as f32) * 2.0 - 1.0
                    } else {
                        0.0
                    };
                    let u_hz =
                        note_hz * 2.0_f32.powf((norm_idx * params.unison_detune_cents) / 1200.0);
                    let u_dt = PolyBlepOsc::dt(u_hz, sr);
                    let s = uosc.next_sample(params.osc1_wave, u_dt);
                    let spread = norm_idx * params.stereo_spread;
                    sum_l += s * (1.0 - spread * 0.45);
                    sum_r += s * (1.0 + spread * 0.45);
                }
                let u_norm = 1.0 / (count as f32).sqrt();
                let mut mono_l = sum_l * u_norm;
                let mut mono_r = sum_r * u_norm;

                if params.osc2_level > 0.001 {
                    let osc2_semi = params.osc2_semitones + params.osc2_detune_cents / 100.0;
                    let hz2 = note_hz * 2.0_f32.powf(osc2_semi / 12.0);
                    let s2 = osc2.next_sample(params.osc2_wave, PolyBlepOsc::dt(hz2, sr))
                        * params.osc2_level;
                    mono_l += s2;
                    mono_r += s2;
                }
                if params.sub_level > 0.001 {
                    let s_sub = sub_osc
                        .next_sample(Waveform::Square, PolyBlepOsc::dt(note_hz * 0.5, sr))
                        * params.sub_level;
                    mono_l += s_sub;
                    mono_r += s_sub;
                }
                if params.noise_level > 0.001 {
                    let n = noise_rng.next_pink() * params.noise_level;
                    mono_l += n;
                    mono_r += n;
                }

                // Filter cutoff with velocity scaling, keytracking, envelope, and LFO
                let key_factor = (note_hz / 261.63).powf(params.keytrack.clamp(0.0, 1.0));
                let cutoff = (params.cutoff_hz * key_factor * (0.55 + 0.45 * vel)
                    + params.filter_env_amt * (*filter_env) * (0.5 + 0.5 * vel)
                    + params.lfo_filter_amt * lfo_val)
                    .clamp(35.0, 0.45 * sr);

                // Filter both sides: the unison/stereo spread must go through the same filter,
                // otherwise bright unfiltered detuned saws leak around every filter sweep.
                let (mut fl, mut fr) = filter.process(
                    mono_l,
                    mono_r,
                    cutoff,
                    params.resonance_q,
                    sr,
                    params.filter_mode,
                );

                if let Some((fmt_l, fmt_r)) = formants {
                    let mix = params.formant_mix;
                    fl = fl * (1.0 - mix) + fmt_l.process(fl) * 1.35 * mix;
                    fr = fr * (1.0 - mix) + fmt_r.process(fr) * 1.35 * mix;
                }

                let mid = 0.5 * (fl + fr);
                let side = 0.5 * (fl - fr) * 0.65;
                let amp = env * (0.35 + 0.65 * vel);
                ((mid + side) * amp, (mid - side) * amp)
            }
        };

        let post = self.gain * expression * self.steal_gain;
        out_l = soft_limit(out_l * self.raw_trim) * post;
        out_r = soft_limit(out_r * self.raw_trim) * post;
        self.last_level = 0.5 * (out_l.abs() + out_r.abs());
        (out_l, out_r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::get_preset;

    fn render_plucked_voice(age: u64, sr: f32, seconds: f32) -> Vec<f32> {
        let preset = get_preset(24); // Acoustic Guitar (Nylon)
        let mut voice = Voice::new(0, 60, 100, preset, sr, age, 0.0, 0.0);
        let frames = (seconds * sr) as usize;
        (0..frames)
            .map(|_| {
                let (l, r) = voice.render_sample(sr, 1.0, 0.0, 1.0);
                assert!(l.is_finite() && r.is_finite());
                0.5 * (l + r)
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples.iter().map(|&x| (x as f64) * (x as f64)).sum();
        (sum / samples.len() as f64).sqrt() as f32
    }

    #[test]
    fn plucked_voice_seed_is_deterministic_and_changes_attack_and_sustain() {
        let sr = 44100.0;
        let a = render_plucked_voice(17, sr, 0.8);
        let b = render_plucked_voice(17, sr, 0.8);
        assert_eq!(a, b);
        let c = render_plucked_voice(29, sr, 0.8);
        for (label, lo, hi) in [
            ("attack", 0.0_f32, 0.15_f32),
            ("sustain", 0.35_f32, 0.75_f32),
        ] {
            let (lo, hi) = ((lo * sr) as usize, (hi * sr) as usize);
            let diff: Vec<f32> = a[lo..hi]
                .iter()
                .zip(&c[lo..hi])
                .map(|(x, y)| x - y)
                .collect();
            let rel = rms(&diff) / rms(&a[lo..hi]).max(1e-6);
            assert!(
                rel > 0.02,
                "{label} is too voice-seed-invariant: relative difference {rel:.4}"
            );
        }
    }

    /// PR #21 review regression: a held Rhodes (GM 4) note must not be
    /// terminated by a single near-zero sample once it passes 2.5 s while
    /// its resonators are still audible.
    #[test]
    fn held_rhodes_note_survives_past_2_5_seconds() {
        let sr = 44_100.0_f32;
        let preset = get_preset(4);
        let mut voice = Voice::new(0, 60, 100, preset, sr, 1, 0.0, 0.0);
        let total = (5.0 * sr) as usize;
        let mut peak_after_2_6 = 0.0_f32;
        for i in 0..total {
            let (l, _r) = voice.render_sample(sr, 1.0, 0.0, 1.0);
            if i as f32 > 2.6 * sr {
                peak_after_2_6 = peak_after_2_6.max(l.abs());
            }
        }
        assert!(
            peak_after_2_6 > 1e-4,
            "Rhodes decay was cut off early: peak after 2.6 s = {peak_after_2_6}"
        );
    }
}
