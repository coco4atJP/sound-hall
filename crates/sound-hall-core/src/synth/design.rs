//! Discoverable patch controls shared by the Rust API and score authoring tools.
//!
//! Start with a copy of a bank preset. The original bank stays immutable. Envelope
//! times are seconds, frequencies are Hz, gains are linear unless labelled `db`.
//! Operator 1 is the first carrier, operator 4 receives feedback. A nonzero
//! `opN.fixed_hz` bypasses ratio and detuning. Pulse widths and custom formant
//! bands appear after the corresponding waveform / formant has been selected.
//!
//! ```
//! use sound_hall_core::{get_preset, SoundHallEngine, synth::design::edit_patch};
//! let mut patch = *get_preset(5);
//! edit_patch(&mut patch, "op2.ratio", 2.01)?;
//! edit_patch(&mut patch, "op2.decay", 0.44)?;
//! let mut engine = SoundHallEngine::new(44100.0);
//! engine.set_patch(2, patch)?;
//! engine.note_on(2, 64, 98);
//! # Ok::<(), String>(())
//! ```

use super::patch::{FmAlgorithm, PresetMetadata, SynthEngineKind};
use crate::dsp::{
    envelope::AdsrParams,
    filter::{FormantPreset, SvfMode},
    modal::MAX_MODES,
    oscillator::Waveform,
    waveguide::WindType,
};

/// One editable control. Limits are inclusive. For an enumeration, `choices`
/// lists the labels in index order starting at zero; otherwise it is empty.
#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub key: String,
    pub min: f32,
    pub max: f32,
    pub value: f32,
    pub discrete: bool,
    pub choices: &'static [&'static str],
}

/// All controls applicable to this patch, including their current settings.
pub fn parameters(patch: &PresetMetadata) -> Vec<Parameter> {
    let mut out = Vec::new();
    // Inspection reads raw values, including invalid numeric settings, so a
    // caller can diagnose a manually constructed patch.
    let mut snapshot = *patch;
    let _ = Access::List(&mut out).walk(&mut snapshot);
    out
}

/// Set one control, rejecting unknown names, non-finite or out-of-bounds values,
/// and fractional choices. An error leaves the caller's patch unchanged.
pub fn edit_patch(patch: &mut PresetMetadata, key: &str, value: f32) -> Result<(), String> {
    let mut candidate = *patch;
    let mut access = Access::Edit {
        key,
        value,
        found: false,
    };
    access.walk(&mut candidate)?;
    if matches!(access, Access::Edit { found: false, .. }) {
        return Err(format!(
            "unknown parameter '{key}' for {}",
            patch.patch.engine_name()
        ));
    }
    *patch = candidate;
    Ok(())
}

/// Validate the complete patch, including fields set directly through Rust.
pub fn validate_patch(patch: &PresetMetadata) -> Result<(), String> {
    if patch.bank > 127 || patch.program > 127 {
        return Err("bank and program must be in 0..=127".into());
    }
    if let SynthEngineKind::ModalPercussion(p) = patch.patch {
        if p.modes.is_empty()
            || p.modes.len() > MAX_MODES
            || p.modes.iter().any(|m| {
                !(0.001..=256.0).contains(&m.ratio)
                    || !(0.0..=32.0).contains(&m.amp)
                    || !(0.0001..=120.0).contains(&m.decay)
            })
        {
            return Err("invalid modal resonator table".into());
        }
    }
    let mut snapshot = *patch;
    Access::Check.walk(&mut snapshot)
}

// One traversal is the source of truth for both discovery and validation.
// Static control keys keep successful patch installation allocation-free.
enum Access<'a> {
    List(&'a mut Vec<Parameter>),
    Edit {
        key: &'a str,
        value: f32,
        found: bool,
    },
    Check,
}

// The same control labels are used for discovery, editing and error messages,
// including validating a hand-built patch without allocating on playback.
macro_rules! band_keys {
    ($name:literal, $level:literal) => {
        [
            [
                concat!($name, "1.hz"),
                concat!($name, "1.q"),
                concat!($name, "1.", $level),
            ],
            [
                concat!($name, "2.hz"),
                concat!($name, "2.q"),
                concat!($name, "2.", $level),
            ],
            [
                concat!($name, "3.hz"),
                concat!($name, "3.q"),
                concat!($name, "3.", $level),
            ],
        ]
    };
}

impl Access<'_> {
    fn field(
        &mut self,
        key: &str,
        val: &mut f32,
        min: f32,
        max: f32,
        discrete: bool,
        choices: &'static [&'static str],
    ) -> Result<(), String> {
        match self {
            Self::List(list) => {
                list.push(Parameter {
                    key: key.into(),
                    min,
                    max,
                    value: *val,
                    discrete,
                    choices,
                });
                return Ok(());
            }
            Self::Edit {
                key: requested,
                value,
                found,
            } => {
                if *requested != key {
                    return Ok(());
                }
                *found = true;
                *val = *value;
            }
            Self::Check => {}
        }
        if !(min..=max).contains(val) || (discrete && val.fract() != 0.0) {
            let kind = if discrete {
                "an integer"
            } else {
                "a finite number"
            };
            return Err(format!(
                "'{key}' expects {kind} in {min}..={max}, got {val}"
            ));
        }
        Ok(())
    }

    fn real(&mut self, key: &str, val: &mut f32, min: f32, max: f32) -> Result<(), String> {
        self.field(key, val, min, max, false, &[])
    }

    fn count(&mut self, key: &str, val: &mut u8, min: u8, max: u8) -> Result<(), String> {
        let mut index = f32::from(*val);
        self.field(key, &mut index, min.into(), max.into(), true, &[])?;
        *val = index as u8;
        Ok(())
    }

    fn select<T: Copy + PartialEq>(
        &mut self,
        key: &str,
        val: &mut T,
        choices: &'static [&'static str],
        values: &[T],
    ) -> Result<(), String> {
        debug_assert_eq!(choices.len(), values.len());
        let mut index = values
            .iter()
            .position(|v| v == val)
            .ok_or_else(|| format!("invalid '{key}' selection"))? as f32;
        self.field(
            key,
            &mut index,
            0.0,
            (values.len() - 1) as f32,
            true,
            choices,
        )?;
        *val = values[index as usize];
        Ok(())
    }

    fn flag(&mut self, key: &str, value: &mut bool) -> Result<(), String> {
        self.select(key, value, &["off", "on"], &[false, true])
    }

    fn envelope(&mut self, e: &mut AdsrParams) -> Result<(), String> {
        self.real("attack", &mut e.attack, 0.0, 30.0)?;
        self.real("decay", &mut e.decay, 0.0, 60.0)?;
        self.real("sustain", &mut e.sustain, 0.0, 1.0)?;
        self.real("release", &mut e.release, 0.0, 60.0)
    }

    fn wave(&mut self, key: &str, width_key: &str, wave: &mut Waveform) -> Result<(), String> {
        use Waveform::*;
        let pulse = match *wave {
            Pulse(w) => Pulse(w),
            _ => Pulse(0.25),
        };
        self.select(
            key,
            wave,
            &[
                "sine",
                "triangle",
                "saw",
                "square",
                "pulse",
                "white_noise",
                "pink_noise",
            ],
            &[Sine, Triangle, Saw, Square, pulse, WhiteNoise, PinkNoise],
        )?;
        if let Pulse(width) = wave {
            self.real(width_key, width, 0.05, 0.95)?;
        }
        Ok(())
    }

    fn formant(&mut self, shape: &mut Option<FormantPreset>) -> Result<(), String> {
        use FormantPreset::*;
        let custom = match *shape {
            Some(Custom(c)) => Custom(c),
            _ => Custom([(730.0, 7.0, 1.0), (1090.0, 9.0, 0.7), (2440.0, 11.0, 0.35)]),
        };
        self.select(
            "formant",
            shape,
            &[
                "none",
                "aa",
                "oo",
                "ee",
                "choir",
                "nasal",
                "brass_mute",
                "custom",
            ],
            &[
                None,
                Some(Aa),
                Some(Oo),
                Some(Ee),
                Some(Choir),
                Some(Nasal),
                Some(BrassMute),
                Some(custom),
            ],
        )?;
        if let Some(Custom(bands)) = shape {
            self.bands(bands, band_keys!("formant", "gain"), 4.0)?;
        }
        Ok(())
    }

    fn bands(
        &mut self,
        bands: &mut [(f32, f32, f32); 3],
        keys: [[&str; 3]; 3],
        gain_limit: f32,
    ) -> Result<(), String> {
        for ((hz, q, gain), [freq_key, q_key, gain_key]) in bands.iter_mut().zip(keys) {
            self.real(freq_key, hz, 0.0, 24000.0)?;
            self.real(q_key, q, 0.0, 24.0)?;
            self.real(gain_key, gain, -gain_limit, gain_limit)?;
        }
        Ok(())
    }

    fn walk(&mut self, patch: &mut PresetMetadata) -> Result<(), String> {
        macro_rules! fields {
            ($p:expr, $($key:ident: $lo:expr, $hi:expr);+ $(;)?) => {
                $(self.real(stringify!($key), &mut $p.$key, $lo, $hi)?;)+
            };
        }
        fields!(patch, gain: 0.0, 128.0; default_reverb: 0.0, 1.0);
        if !patch.patch.is_physical_modeling() {
            self.real("default_chorus", &mut patch.default_chorus, 0.0, 1.0)?;
        }
        match &mut patch.patch {
            SynthEngineKind::PluckedString(p) => {
                fields!(p, pick_pos: 0.04, 0.5; brightness: 0.05, 0.99; rt60: 0.05, 60.0;
                    release_damping: 0.01, 10.0; stiffness: 0.0, 0.95; buzz: 0.0, 1.0;
                    body_dry: 0.0, 2.0; body_wet: 0.0, 2.0; distortion: 0.0, 1.0);
                self.bands(&mut p.body_specs, band_keys!("body", "gain"), 4.0)?;
                self.flag("palm_mute", &mut p.palm_mute)?;
                self.flag("octave_double", &mut p.octave_double)?;
                self.flag("harmonic_bell", &mut p.harmonic_bell)?;
            }
            SynthEngineKind::HammeredString(p) => {
                self.count("unison_count", &mut p.unison_count, 1, 3)?;
                fields!(p, detune_cents: 0.0, 50.0; brightness: 0.288, 1.44;
                    stiffness: 0.064, 0.96; prompt_decay: 0.056, 0.84; after_decay: 1.4, 21.0;
                    release_damping: 0.02, 1.0; hammer_thump: 0.0, 2.0;
                    stereo_width: 0.0, 1.0; soundboard: 0.0, 1.0);
            }
            SynthEngineKind::BowedString(p) => {
                self.envelope(&mut p.adsr)?;
                fields!(p, bow_pressure: 0.1, 1.0; brightness: 0.1, 0.98;
                    rosin_noise: 0.0, 0.5; ensemble_detune: 0.0, 0.05; body_scale: 0.15, 1.5;
                    vibrato_rate: 0.0, 30.0; vibrato_depth_cents: 0.0, 200.0; tremolo_hz: 0.0, 40.0);
            }
            SynthEngineKind::WindBore(p) => {
                use WindType::*;
                self.envelope(&mut p.adsr)?;
                self.select(
                    "wind_type",
                    &mut p.wind_type,
                    &["flute_jet", "single_reed", "double_reed", "lip_reed"],
                    &[FluteJet, SingleReed, DoubleReed, LipReed],
                )?;
                self.flag("cylindrical_odd", &mut p.cylindrical_odd)?;
                self.flag("drone_fifth", &mut p.drone_fifth)?;
                self.count("section_voices", &mut p.section_voices, 1, 8)?;
                self.formant(&mut p.formant)?;
                fields!(p, breath_noise: 0.0, 0.8; brightness: 0.1, 1.0;
                    scoop_cents: -1200.0, 1200.0; scoop_time: 0.005, 3.0; formant_mix: 0.0, 1.0;
                    vibrato_rate: 0.0, 30.0; vibrato_depth_cents: 0.0, 200.0; section_detune_cents: 0.0, 100.0);
                fields!(p.voicing, tilt_hz:100.0, 24000.0; dynamic_tilt:0.0, 1.0; radiation_hp_hz:0.0, 18000.0);
                self.bands(&mut p.voicing.formants, band_keys!("bell", "db"), 24.0)?;
            }
            SynthEngineKind::ModalPercussion(p) => {
                fields!(p, mallet_hardness: 0.05, 1.0; noise_amt: 0.0, 1.0; strike_position: 0.0, 1.0;
                    tremolo_hz: 0.0, 40.0; tremolo_depth: 0.0, 0.95; release_time: 0.04, 30.0;
                    re_strike_delay: 0.0, 8.0);
            }
            SynthEngineKind::Fm4Op(p) => {
                use FmAlgorithm::*;
                self.envelope(&mut p.adsr)?;
                self.select(
                    "algorithm",
                    &mut p.algorithm,
                    &["stack4", "dual2x2", "three_to_one", "parallel"],
                    &[Stack4, Dual2x2, ThreeToOne, Parallel],
                )?;
                fields!(p, feedback: -1.0, 1.0; vibrato_rate: 0.0, 30.0; vibrato_depth_cents: 0.0, 200.0);
                macro_rules! operator {
                    ($prefix:literal, $index:literal) => {{
                        let op = &mut p.ops[$index];
                        self.real(concat!($prefix, ".ratio"), &mut op.ratio, 0.001, 64.0)?;
                        self.real(
                            concat!($prefix, ".detune_cents"),
                            &mut op.detune_cents,
                            -1200.0,
                            1200.0,
                        )?;
                        self.real(concat!($prefix, ".level"), &mut op.level, 0.0, 8.0)?;
                        self.real(concat!($prefix, ".decay"), &mut op.decay, 0.01, 60.0)?;
                        self.real(concat!($prefix, ".sustain"), &mut op.sustain, 0.0, 1.0)?;
                        self.real(concat!($prefix, ".vel_sens"), &mut op.vel_sens, 0.0, 1.0)?;
                        self.real(
                            concat!($prefix, ".fixed_hz"),
                            &mut op.fixed_hz,
                            0.0,
                            24000.0,
                        )?;
                    }};
                }
                operator!("op1", 0);
                operator!("op2", 1);
                operator!("op3", 2);
                operator!("op4", 3);
            }
            SynthEngineKind::AdditiveOrgan(p) => {
                self.envelope(&mut p.adsr)?;
                fields!(p, key_click: 0.0, 1.0; percussion_level: 0.0, 2.0; percussion_harmonic: 0.25, 16.0;
                    rotary_speed: 0.0, 30.0; rotary_depth: 0.0, 1.0; overdrive: 0.0, 1.0; breathiness: 0.0, 1.0);
                for (key, bar) in [
                    "drawbar1", "drawbar2", "drawbar3", "drawbar4", "drawbar5", "drawbar6",
                    "drawbar7", "drawbar8", "drawbar9",
                ]
                .into_iter()
                .zip(&mut p.drawbars)
                {
                    self.real(key, bar, 0.0, 2.0)?;
                }
            }
            SynthEngineKind::FormantSubtractive(p) => {
                use SvfMode::*;
                self.envelope(&mut p.adsr)?;
                self.wave("osc1_wave", "osc1_width", &mut p.osc1_wave)?;
                self.wave("osc2_wave", "osc2_width", &mut p.osc2_wave)?;
                self.count("unison_voices", &mut p.unison_voices, 1, 5)?;
                self.select(
                    "filter_mode",
                    &mut p.filter_mode,
                    &["low_pass", "high_pass", "band_pass", "notch", "peak"],
                    &[LowPass, HighPass, BandPass, Notch, Peak],
                )?;
                self.formant(&mut p.formant)?;
                fields!(p, osc2_semitones: -48.0, 48.0; osc2_detune_cents: -100.0, 100.0;
                    osc2_level: 0.0, 4.0; unison_detune_cents: 0.0, 100.0; stereo_spread: 0.0, 2.0;
                    sub_level: 0.0, 2.0; noise_level: 0.0, 2.0;
                    cutoff_hz: 35.0, 24000.0; resonance_q: 0.5, 18.0;
                    filter_env_amt: -24000.0, 24000.0; filter_env_decay: 0.015, 60.0; keytrack: 0.0, 1.0;
                    formant_mix: 0.0, 1.0; pitch_env_semitones: -60.0, 60.0; pitch_env_decay: 0.01, 60.0;
                    lfo_rate: 0.0, 100.0; lfo_depth_cents: 0.0, 2400.0; lfo_filter_amt: -24000.0, 24000.0);
            }
        }
        Ok(())
    }
}
