//! Per-key physical data of a concert grand and the note parameters derived from it.
//!
//! Sources for the scale data are the published measurements of large grands (Conklin's
//! scale designs, Chaigne & Askenfelt's hammer/string parameters, Giordano's felt data,
//! Young's and Fletcher's inharmonicity curves, Railsback stretch tuning, Weinreich's
//! coupled-unison decay measurements and Bank's per-partial decay fits).
//!
//! Where a quantity could be measured on a real instrument it is fitted to recordings instead:
//! the decay tables (bridge loss, aftersound, high-frequency loss) and the inharmonicity are
//! fitted note by note to the Salamander Grand Piano V3 samples (a concert grand recorded by
//! Alexander Holm, CC-BY 3.0), see `tools/piano-fit/`.

use crate::dsp::math::Rng;
use crate::dsp::profile::SpectralProfile;
use crate::synth::patch::HammeredParams;

/// Piecewise log-linear interpolation of `table` (`(x, y)` pairs, ascending `x`, `y > 0`).
pub(crate) fn interp_log(x: f32, table: &[(f32, f32)]) -> f32 {
    interp(x, table, true)
}

/// Piecewise linear interpolation of `table`.
pub(crate) fn interp_lin(x: f32, table: &[(f32, f32)]) -> f32 {
    interp(x, table, false)
}

fn interp(x: f32, table: &[(f32, f32)], log: bool) -> f32 {
    let first = table[0];
    let last = table[table.len() - 1];
    if x <= first.0 {
        return first.1;
    }
    if x >= last.0 {
        return last.1;
    }
    for w in table.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        if x <= x1 {
            let t = (x - x0) / (x1 - x0);
            return if log {
                (y0.ln() + (y1.ln() - y0.ln()) * t).exp()
            } else {
                y0 + (y1 - y0) * t
            };
        }
    }
    last.1
}

/// Railsback stretch of an aurally tuned grand (cents vs. equal temperament): octaves are
/// widened to match the inharmonic partials, flat in the low bass, sharp in the top.
pub fn stretch_cents(note: f32) -> f32 {
    interp_lin(
        note,
        &[
            (21.0, -18.0),
            (33.0, -8.0),
            (45.0, -3.0),
            (57.0, -0.8),
            (69.0, 0.0),
            (81.0, 1.5),
            (93.0, 6.0),
            (100.0, 12.0),
            (108.0, 22.0),
        ],
    )
}

/// Inharmonicity coefficient `B` (`f_n = n·f0·√(1 + B n²)`).
///
/// U-shaped: stiff wound strings at the very bottom, a minimum around the bass break,
/// ~3e-4 at middle C, rising about a decade every two octaves into the treble (fitted to the
/// partial frequencies of the reference recordings).
pub fn inharmonicity(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 3.2e-4),
            (28.0, 1.5e-4),
            (36.0, 8.8e-5),
            (45.0, 8.8e-5),
            (52.0, 1.3e-4),
            (60.0, 3.0e-4),
            (72.0, 8.4e-4),
            (84.0, 2.3e-3),
            (96.0, 6.0e-3),
            (108.0, 1.5e-2),
        ],
    )
}

/// Speaking length of the string (m).
pub fn speaking_length(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 1.98),
            (33.0, 1.76),
            (45.0, 1.38),
            (48.0, 1.15),
            (60.0, 0.62),
            (72.0, 0.33),
            (84.0, 0.175),
            (96.0, 0.092),
            (108.0, 0.051),
        ],
    )
}

/// String tension (N).
pub fn tension(note: f32) -> f32 {
    interp_lin(
        note,
        &[
            (21.0, 1600.0),
            (40.0, 1300.0),
            (48.0, 900.0),
            (60.0, 760.0),
            (84.0, 700.0),
            (108.0, 650.0),
        ],
    )
}

/// Single-polarisation decay time T60 (s) of the fundamental once the prompt sound has
/// died away ("aftersound"), fitted to the reference recordings. Above C6 their tails are
/// mostly room sound, so there the table follows the fitted early decay and the published
/// trend.
pub fn aftersound_t60(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 76.0),
            (27.0, 64.0),
            (33.0, 52.0),
            (39.0, 44.0),
            (45.0, 37.0),
            (51.0, 31.0),
            (57.0, 26.0),
            (63.0, 22.0),
            (69.0, 19.5),
            (75.0, 17.9),
            (81.0, 14.0),
            (87.0, 8.0),
            (93.0, 5.0),
            (99.0, 4.5),
            (105.0, 4.0),
            (108.0, 3.6),
        ],
    )
}

/// Frequency-dependent string losses: `1/T60(f) = 1/T60(f0) + c·(f² − f0²)`.
/// Fitted to the early decay of the first eight partials of the reference recordings: the
/// upper partials die at nearly the same rate as the fundamental's prompt sound.
pub fn hf_loss(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 8.50e-9),
            (27.0, 9.30e-9),
            (33.0, 1.07e-8),
            (39.0, 1.39e-8),
            (45.0, 1.61e-8),
            (51.0, 2.13e-8),
            (57.0, 2.73e-8),
            (63.0, 2.85e-8),
            (69.0, 2.89e-8),
            (75.0, 3.11e-8),
            (81.0, 3.06e-8),
            (87.0, 3.00e-8),
            (93.0, 3.21e-8),
            (99.0, 3.45e-8),
            (105.0, 3.50e-8),
            (108.0, 3.61e-8),
        ],
    )
}

/// Loss rate (1/s, amplitude) of the unison's in-phase motion through the bridge into the
/// soundboard: sets how fast the loud "prompt sound" falls into the aftersound. Fitted to
/// the first second of the reference recordings, where the fundamental falls 20–35 dB/s from
/// the middle up while the aftersound behind it lasts for many seconds.
pub fn bridge_loss(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 0.35),
            (27.0, 0.37),
            (33.0, 0.47),
            (39.0, 0.6),
            (45.0, 0.76),
            (51.0, 1.03),
            (57.0, 1.5),
            (63.0, 2.13),
            (69.0, 2.71),
            (75.0, 3.56),
            (81.0, 4.62),
            (87.0, 5.58),
            (93.0, 5.59),
            (99.0, 4.2),
            (105.0, 3.0),
            (108.0, 2.6),
        ],
    )
}

/// Strike point as a fraction of the speaking length.
pub fn strike_position(note: f32) -> f32 {
    interp_lin(
        note,
        &[
            (21.0, 0.120),
            (60.0, 0.122),
            (84.0, 0.095),
            (96.0, 0.075),
            (108.0, 0.060),
        ],
    )
}

/// Effective hammer mass at the strike point (kg), after Chaigne & Askenfelt.
pub fn hammer_mass(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 0.0062),
            (36.0, 0.0049),
            (60.0, 0.0030),
            (91.0, 0.0022),
            (108.0, 0.0018),
        ],
    )
}

/// Felt stiffness law `F = K·δ^p`: (K, p). Treble hammers are smaller and much harder.
pub fn felt(note: f32) -> (f32, f32) {
    let p = interp_lin(note, &[(21.0, 2.3), (60.0, 2.5), (84.0, 2.8), (108.0, 2.8)]);
    let k = interp_log(
        note,
        &[
            (21.0, 1.0e8),
            (36.0, 4.0e8),
            (60.0, 4.5e9),
            (84.0, 1.0e11),
            (96.0, 4.0e11),
            (108.0, 2.5e12),
        ],
    );
    (k, p)
}

/// Hysteresis of the hammer felt (s). Felt is a hereditary material: under fast
/// compression it is stiffer than under slow, so the force pulse rises steeply and falls
/// slowly. That asymmetry, not the pulse length alone, gives the attack its brilliance.
/// Scaled with each register's contact time.
pub fn felt_hysteresis(note: f32) -> f32 {
    interp_log(
        note,
        &[
            (21.0, 4.0e-4),
            (60.0, 2.5e-4),
            (84.0, 1.4e-4),
            (108.0, 3.0e-5),
        ],
    )
}

/// Hammer speed (m/s) for a normalised MIDI velocity: ~0.7 m/s at pp to ~6 m/s at fff.
pub fn hammer_velocity(velocity: f32) -> f32 {
    0.35 * (2.85 * velocity.clamp(0.0, 1.0)).exp()
}

/// Number of strings per key on a concert grand.
pub fn unison_strings(note: u8) -> usize {
    if note < 29 {
        1
    } else if note < 46 {
        2
    } else {
        3
    }
}

/// Preset-level voicing of the piano model, derived from [`HammeredParams`].
#[derive(Clone, Copy, Debug)]
pub struct PianoVoicing {
    pub max_unison: usize,
    /// Typical unison mistuning (cents).
    pub detune_cents: f32,
    /// Felt hardness relative to a standard concert voicing (1.0).
    pub hardness: f32,
    /// Inharmonicity scale (1.0 = concert grand scale).
    pub inharm_scale: f32,
    /// Prompt-sound coupling scale.
    pub coupling: f32,
    /// Sustain (decay time) scale.
    pub sustain: f32,
    /// Damper decay time in the middle register (s).
    pub damper_t60: f32,
    /// Level of key, keybed and damper noises.
    pub mechanics: f32,
    /// Stereo spread of the keyboard.
    pub width: f32,
    /// Measured spectral balance the partials are weighted by, if any.
    pub spectrum: Option<&'static SpectralProfile>,
}

impl PianoVoicing {
    pub fn from_params(p: &HammeredParams) -> Self {
        Self {
            max_unison: p.unison_count.clamp(1, 3) as usize,
            detune_cents: p.detune_cents.max(0.0),
            hardness: (p.brightness / 0.72).clamp(0.4, 2.0),
            inharm_scale: (p.stiffness / 0.32).clamp(0.2, 3.0).powi(2),
            coupling: (p.prompt_decay / 0.28).clamp(0.2, 3.0),
            sustain: (p.after_decay / 7.0).clamp(0.2, 3.0),
            damper_t60: p.release_damping.clamp(0.02, 1.0),
            mechanics: p.hammer_thump.clamp(0.0, 2.0),
            width: p.stereo_width.clamp(0.0, 1.0),
            spectrum: Some(&super::measured::GRAND_SPECTRUM),
        }
    }
}

/// Everything needed to build the strings and hammer of one key.
#[derive(Clone, Debug)]
pub struct NoteParams {
    pub note: u8,
    /// Nominal (stretched) fundamental of the string (Hz).
    pub f0: f32,
    pub strings: usize,
    /// Per-string mistuning (cents).
    pub detune_cents: [f32; 3],
    /// Horizontal-polarisation frequency offset (cents).
    pub horiz_cents: f32,
    pub inharm: f32,
    pub strike: f32,
    pub length: f32,
    pub tension: f32,
    /// Linear mass density (kg/m).
    pub mu: f32,
    pub hammer_mass: f32,
    pub felt_k: f32,
    pub felt_p: f32,
    /// Felt hysteresis time constant (s): how strongly the force follows compression rate.
    pub felt_hyst: f32,
    pub hammer_velocity: f32,
    pub t60_f0: f32,
    pub hf_loss: f32,
    /// Bridge loss rate of the in-phase unison motion (1/s).
    pub bridge_sigma: f32,
    /// Horizontal polarisation: fraction of the hammer impulse it receives and its relative
    /// coupling to the bridge.
    pub horiz_in: f32,
    pub horiz_out: f32,
    pub f_limit: f32,
    pub damped: bool,
    pub damper_t60: f32,
    /// Key position on the stereo bus (−1 bass .. +1 treble), already scaled by width.
    pub pan: f32,
    /// Longitudinal (phantom partial) generator: centre frequency and gain.
    pub long_freq: f32,
    pub phantom_gain: f32,
    pub mechanics: f32,
    pub velocity: f32,
    pub seed: u64,
    /// Measured spectral balance (see [`PianoVoicing::spectrum`]).
    pub spectrum: Option<&'static SpectralProfile>,
}

impl NoteParams {
    pub fn new(note: u8, velocity: f32, voicing: &PianoVoicing, sr: f32) -> Self {
        let kb = note as f32;
        let f0 = 440.0 * 2.0_f32.powf((kb - 69.0 + stretch_cents(kb) / 100.0) / 12.0);
        let strings = unison_strings(note).min(voicing.max_unison);
        // Unisons are never perfectly in tune; the same key always beats the same way.
        let seed = 0x51A0_C0DE_u64 ^ (note as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut rng = Rng::new(seed);
        let pattern: [f32; 3] = match strings {
            1 => [0.0, 0.0, 0.0],
            2 => [-0.5, 0.5, 0.0],
            _ => [0.0, 0.8, -0.8],
        };
        // A tuner sets the unisons by ear until their beats are slow, and beats are heard in
        // hertz, not cents: the residual mistuning is a roughly constant beat rate, so in
        // cents it shrinks as the pitch rises. (Bass unisons are judged on their partials
        // near middle C, so below it the mistuning stays constant in cents.) A constant cent
        // spread instead makes treble unisons beat several times a second and cancel each
        // other within half a second: the note "plinks" and dies like a plucked string.
        // Deliberate mistuning beyond a tuner's residual (a honky-tonk voicing) is kept in
        // cents, as an out-of-tune piano has it.
        let hz_rule = (UNISON_REF_HZ / f0).min(1.0);
        let residual = voicing.detune_cents.min(UNISON_RESIDUAL_CENTS);
        let spread = residual * hz_rule + (voicing.detune_cents - residual);
        let mut detune_cents = [0.0_f32; 3];
        for (i, (d, &pat)) in detune_cents.iter_mut().zip(&pattern).enumerate() {
            let jitter = 0.5 + rng.next_f32_unipolar();
            let tiny = 0.03 * i as f32; // keep the strings distinct even at zero detune
            *d = pat * spread * jitter + (0.15 * rng.next_f32_bipolar() + tiny) * hz_rule;
        }
        let horiz_cents = 0.25 + 0.5 * rng.next_f32_unipolar();

        let length = speaking_length(kb);
        let tension = tension(kb);
        let mu = tension / (2.0 * length * f0).powi(2);
        let (k, p) = felt(kb);
        let bassness = ((60.0 - kb) / 39.0).clamp(0.0, 1.0);
        let width_pos = ((kb - 64.5) / 43.5).clamp(-1.0, 1.0);

        // Longitudinal string modes sit ~14–17× above the fundamental; the bass strings'
        // stretching (∝ displacement²) drives them, which radiates "phantom" partials.
        let long_freq = (if note < 52 { 17.0 } else { 14.0 } * f0).min(0.4 * sr);
        let wound = interp_lin(kb, &[(21.0, 5.0), (40.0, 3.0), (47.0, 1.3), (48.0, 1.0)]);
        let ea = 2.0e11 * mu / (7850.0 * wound);
        let fade = ((72.0 - kb) / 24.0).clamp(0.0, 1.0);
        let phantom_gain = PHANTOM_K * ea / (tension * tension) * fade;

        Self {
            note,
            f0,
            strings,
            detune_cents,
            horiz_cents,
            inharm: (inharmonicity(kb) * voicing.inharm_scale).min(0.05),
            strike: strike_position(kb),
            length,
            tension,
            mu,
            hammer_mass: hammer_mass(kb),
            felt_k: k * voicing.hardness.powi(3),
            felt_p: p,
            felt_hyst: felt_hysteresis(kb),
            hammer_velocity: hammer_velocity(velocity),
            t60_f0: aftersound_t60(kb) * voicing.sustain,
            hf_loss: hf_loss(kb),
            bridge_sigma: bridge_loss(kb) * voicing.coupling,
            horiz_in: 0.18,
            horiz_out: 0.7,
            f_limit: (0.45 * sr).min(16_000.0),
            damped: note <= 88,
            damper_t60: voicing.damper_t60 * (1.0 + 4.0 * bassness),
            pan: width_pos * voicing.width * 0.6,
            long_freq,
            phantom_gain,
            mechanics: voicing.mechanics,
            velocity: velocity.clamp(0.0, 1.0),
            seed,
            spectrum: voicing.spectrum,
        }
    }
}

/// Pitch at which a voicing's unison mistuning (in cents) applies; above it the mistuning
/// is held at the same beat rate in hertz.
const UNISON_REF_HZ: f32 = 262.0;
/// Largest unison mistuning (cents at middle C) that counts as a tuner's residual.
const UNISON_RESIDUAL_CENTS: f32 = 1.5;

/// Overall scale of the phantom-partial generator, set so the phantoms sit about
/// 30 dB below the whole note at A0 fortissimo and fall away quickly at lighter blows.
const PHANTOM_K: f32 = 0.02;
