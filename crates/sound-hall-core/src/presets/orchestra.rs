//! SoundHall Symphonic Orchestra bank — MIDI Bank Select MSB 2.
//!
//! Expands the General MIDI orchestral palette with auxiliary woodwinds, specialized brass,
//! dedicated violin-family sections and articulations (spiccato, con sordino, pizzicato),
//! and symphonic percussion. Every voice is grounded in real orchestral acoustics:
//! cylindrical odd-harmonic clarinets, double-reed formants, flared lip-reed brass with
//! dynamic bell radiation, scaled violin-family bodies with 4-player section detune, and
//! measured membrane, plate, and bar modal ratios.

use crate::dsp::envelope::AdsrParams;
use crate::dsp::filter::{FormantPreset, SvfMode};
use crate::dsp::modal::ModeSpec;
use crate::dsp::oscillator::Waveform;
use crate::dsp::waveguide::{WindType, WindVoicing};
use crate::synth::patch::{
    BowedParams, GmFamily, ModalParams, PluckedParams, PresetMetadata, SubParams, SynthEngineKind,
    WindParams,
};

/// Bank Select MSB (CC 0) value of the Symphonic Orchestra bank.
pub const ORCHESTRA_BANK: u8 = 2;

/// Number of instruments in the Symphonic Orchestra bank.
pub const ORCHESTRA_COUNT: usize = 28;

/// Concert bass drum (gran cassa): large air-loaded double-headed circular membrane with
/// closely spaced low modes that blend into a deep, indefinite symphonic boom.
const CONCERT_BASS_DRUM_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 1.00, 2.80),
    ModeSpec::new(1.38, 0.62, 1.95),
    ModeSpec::new(1.79, 0.40, 1.25),
    ModeSpec::new(2.16, 0.28, 0.85),
    ModeSpec::new(2.55, 0.18, 0.55),
    ModeSpec::new(3.02, 0.11, 0.35),
    ModeSpec::new(3.65, 0.06, 0.22),
];

/// Concert snare drum: high-tension circular membrane (Bessel mode ratios) paired with
/// crisp snare-wire noise excitation.
const CONCERT_SNARE_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 0.68, 0.15),
    ModeSpec::new(1.59, 0.44, 0.11),
    ModeSpec::new(2.14, 0.32, 0.085),
    ModeSpec::new(2.30, 0.24, 0.075),
    ModeSpec::new(2.65, 0.20, 0.062),
    ModeSpec::new(2.92, 0.16, 0.052),
    ModeSpec::new(3.16, 0.12, 0.042),
    ModeSpec::new(3.60, 0.09, 0.034),
];

/// Tam-tam (orchestral gong): large flat-rimmed bronze plate with dense, wide-ranging
/// inharmonic modes and a long, shimmering decay.
const TAM_TAM_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 0.85, 6.2),
    ModeSpec::new(1.18, 0.60, 5.6),
    ModeSpec::new(1.54, 0.52, 4.9),
    ModeSpec::new(1.87, 0.46, 4.4),
    ModeSpec::new(2.39, 0.42, 3.8),
    ModeSpec::new(3.11, 0.36, 3.2),
    ModeSpec::new(4.08, 0.30, 2.6),
    ModeSpec::new(5.26, 0.24, 2.1),
    ModeSpec::new(6.73, 0.18, 1.6),
    ModeSpec::new(8.42, 0.13, 1.2),
];

/// Crotales (antique cymbals): thick cast-bronze tuned discs with a pure, long-ringing
/// doublet fundamental and bright, high-Q circular-plate overtones.
const CROTALES_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 1.00, 4.2),
    ModeSpec::new(1.0018, 0.32, 3.8),
    ModeSpec::new(2.76, 0.26, 1.9),
    ModeSpec::new(3.89, 0.15, 1.2),
    ModeSpec::new(5.42, 0.10, 0.75),
    ModeSpec::new(7.15, 0.06, 0.45),
];

/// Orchestral chimes (symphonic tubular bells): suspended brass tubes whose strike modes
/// cluster near 2:3:4 around a long, resonant cathedral bell decay.
const ORCHESTRAL_CHIMES_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 0.90, 3.2),
    ModeSpec::new(1.0025, 0.24, 2.9),
    ModeSpec::new(1.503, 0.52, 2.6),
    ModeSpec::new(2.008, 0.66, 2.3),
    ModeSpec::new(2.49, 0.38, 1.85),
    ModeSpec::new(3.02, 0.28, 1.45),
    ModeSpec::new(3.86, 0.18, 1.05),
    ModeSpec::new(4.74, 0.11, 0.72),
];

/// Orchestral triangle: bent steel rod with dense, silvery, high-Q inharmonic bending and
/// torsional modes that shimmer without a single dominant pitch.
const TRIANGLE_MODES: &[ModeSpec] = &[
    ModeSpec::new(1.00, 0.52, 2.8),
    ModeSpec::new(1.41, 0.48, 2.5),
    ModeSpec::new(1.73, 0.45, 2.2),
    ModeSpec::new(2.24, 0.42, 1.9),
    ModeSpec::new(2.65, 0.36, 1.6),
    ModeSpec::new(3.16, 0.30, 1.3),
    ModeSpec::new(3.74, 0.24, 1.05),
    ModeSpec::new(4.47, 0.18, 0.85),
    ModeSpec::new(5.29, 0.13, 0.65),
];

const NO_FORMANTS: [(f32, f32, f32); 3] = [(0.0, 1.0, 0.0); 3];

#[allow(clippy::too_many_arguments)]
const fn wind(
    wind_type: WindType,
    cylindrical_odd: bool,
    breath_noise: f32,
    brightness: f32,
    scoop_cents: f32,
    scoop_time: f32,
    formant: Option<FormantPreset>,
    formant_mix: f32,
    adsr: AdsrParams,
    vibrato_rate: f32,
    vibrato_depth_cents: f32,
    voicing: WindVoicing,
) -> SynthEngineKind {
    SynthEngineKind::WindBore(WindParams {
        wind_type,
        cylindrical_odd,
        breath_noise,
        brightness,
        scoop_cents,
        scoop_time,
        formant,
        formant_mix,
        adsr,
        vibrato_rate,
        vibrato_depth_cents,
        drone_fifth: false,
        section_voices: 1,
        section_detune_cents: 0.0,
        voicing,
    })
}

#[allow(clippy::too_many_arguments)]
const fn bowed(
    bow_pressure: f32,
    brightness: f32,
    rosin_noise: f32,
    ensemble_detune: f32,
    body_scale: f32,
    adsr: AdsrParams,
    vibrato_rate: f32,
    vibrato_depth_cents: f32,
) -> SynthEngineKind {
    SynthEngineKind::BowedString(BowedParams {
        bow_pressure,
        brightness,
        rosin_noise,
        ensemble_detune,
        body_scale,
        adsr,
        vibrato_rate,
        vibrato_depth_cents,
        tremolo_hz: 0.0,
    })
}

#[allow(clippy::too_many_arguments)]
const fn plucked(
    pick_pos: f32,
    brightness: f32,
    rt60: f32,
    release_damping: f32,
    stiffness: f32,
    body_specs: [(f32, f32, f32); 3],
    body_dry: f32,
    body_wet: f32,
) -> SynthEngineKind {
    SynthEngineKind::PluckedString(PluckedParams {
        pick_pos,
        brightness,
        rt60,
        release_damping,
        stiffness,
        buzz: 0.0,
        body_specs,
        body_dry,
        body_wet,
        distortion: 0.0,
        palm_mute: false,
        octave_double: false,
        harmonic_bell: false,
    })
}

const fn modal(
    modes: &'static [ModeSpec],
    mallet_hardness: f32,
    noise_amt: f32,
    release_time: f32,
) -> SynthEngineKind {
    SynthEngineKind::ModalPercussion(ModalParams {
        modes,
        mallet_hardness,
        noise_amt,
        tremolo_hz: 0.0,
        tremolo_depth: 0.0,
        release_time,
        re_strike_delay: 0.0,
    })
}

#[allow(clippy::too_many_arguments)]
const fn preset(
    program: u8,
    name_en: &'static str,
    name_ja: &'static str,
    family: GmFamily,
    gain: f32,
    default_reverb: f32,
    default_chorus: f32,
    pitch_range: (u8, u8),
    patch: SynthEngineKind,
) -> PresetMetadata {
    PresetMetadata {
        program,
        bank: ORCHESTRA_BANK,
        name_en,
        name_ja,
        family,
        gain,
        default_reverb,
        default_chorus,
        pitch_range,
        patch,
    }
}

/// The Symphonic Orchestra bank (Bank Select MSB 2, programs `0..ORCHESTRA_COUNT`).
pub static ORCHESTRA_PRESETS: [PresetMetadata; ORCHESTRA_COUNT] = [
    // ---- Woodwinds (0..=5) ----
    // 0: Alto Flute — pitched in G, wider bore, warm dark breathy low register
    preset(
        0,
        "Alto Flute",
        "アルト・フルート",
        GmFamily::Pipe,
        6.69,
        0.42,
        0.04,
        (55, 91),
        wind(
            WindType::FluteJet,
            false,
            0.28,
            0.56,
            -18.0,
            0.042,
            None,
            0.0,
            AdsrParams::new(0.055, 0.12, 0.88, 0.13),
            4.9,
            11.0,
            WindVoicing::new(680.0, 0.42, 0.0, NO_FORMANTS),
        ),
    ),
    // 1: Bass Flute — an octave below concert flute, hollow velvety air-jet tone
    preset(
        1,
        "Bass Flute",
        "バス・フルート",
        GmFamily::Pipe,
        6.94,
        0.44,
        0.04,
        (48, 84),
        wind(
            WindType::FluteJet,
            false,
            0.36,
            0.42,
            -20.0,
            0.052,
            None,
            0.0,
            AdsrParams::new(0.068, 0.14, 0.86, 0.15),
            4.5,
            9.0,
            WindVoicing::new(460.0, 0.40, 0.0, NO_FORMANTS),
        ),
    ),
    // 2: Oboe d'Amore — mezzo-soprano oboe in A with pear-shaped bulb bell (Liebesfuss)
    preset(
        2,
        "Oboe d'Amore",
        "オーボエ・ダモーレ",
        GmFamily::Reed,
        4.37,
        0.38,
        0.0,
        (54, 86),
        wind(
            WindType::DoubleReed,
            false,
            0.06,
            0.70,
            0.0,
            0.02,
            Some(FormantPreset::Custom([
                (520.0, 5.2, 0.80),
                (1120.0, 7.0, 0.95),
                (2450.0, 7.5, 0.45),
            ])),
            0.54,
            AdsrParams::new(0.040, 0.13, 0.88, 0.11),
            5.2,
            10.0,
            WindVoicing::new(
                2050.0,
                0.50,
                340.0,
                [(1020.0, 2.2, 9.0), (2600.0, 2.8, 5.0), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 3: Eb Clarinet — soprano clarinet in Eb, bright cutting cylindrical odd-harmonic bore
    preset(
        3,
        "Eb Clarinet",
        "E♭クラリネット",
        GmFamily::Reed,
        1.77,
        0.34,
        0.03,
        (55, 96),
        wind(
            WindType::SingleReed,
            true,
            0.08,
            0.82,
            0.0,
            0.02,
            None,
            0.0,
            AdsrParams::new(0.026, 0.10, 0.88, 0.09),
            5.4,
            7.0,
            WindVoicing::new(
                2400.0,
                0.65,
                210.0,
                [(1950.0, 1.6, 4.5), (3800.0, 2.8, 3.0), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 4: Bass Clarinet — deep woody chalumeau register, cylindrical odd-harmonic resonance
    preset(
        4,
        "Bass Clarinet",
        "バス・クラリネット",
        GmFamily::Reed,
        1.88,
        0.34,
        0.04,
        (34, 77),
        wind(
            WindType::SingleReed,
            true,
            0.09,
            0.48,
            0.0,
            0.025,
            None,
            0.0,
            AdsrParams::new(0.044, 0.14, 0.90, 0.12),
            4.4,
            5.0,
            WindVoicing::new(
                980.0,
                0.62,
                65.0,
                [(680.0, 1.6, 4.0), (1550.0, 2.4, 2.5), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 5: Contrabassoon — sub-octave double reed, massive dark gravelly low formants
    preset(
        5,
        "Contrabassoon",
        "コントラファゴット",
        GmFamily::Reed,
        4.16,
        0.32,
        0.0,
        (22, 58),
        wind(
            WindType::DoubleReed,
            false,
            0.07,
            0.38,
            0.0,
            0.025,
            Some(FormantPreset::Custom([
                (240.0, 4.5, 1.0),
                (560.0, 6.0, 0.85),
                (1180.0, 6.5, 0.35),
            ])),
            0.58,
            AdsrParams::new(0.058, 0.16, 0.90, 0.14),
            3.8,
            4.0,
            WindVoicing::new(
                620.0,
                0.55,
                45.0,
                [(280.0, 2.0, 9.0), (680.0, 2.8, 5.5), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // ---- Brass (6..=13) ----
    // 6: Piccolo Trumpet — half-length Bb/A tube, brilliant crystalline Baroque fanfare voice
    preset(
        6,
        "Piccolo Trumpet",
        "ピッコロ・トランペット",
        GmFamily::Brass,
        2.95,
        0.34,
        0.0,
        (62, 100),
        wind(
            WindType::LipReed,
            false,
            0.09,
            0.92,
            -12.0,
            0.024,
            None,
            0.0,
            AdsrParams::new(0.020, 0.10, 0.86, 0.08),
            5.8,
            7.0,
            WindVoicing::new(
                2450.0,
                0.95,
                520.0,
                [(1850.0, 1.3, 8.0), (3600.0, 2.2, 4.5), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 7: Cornet — more conical bore and deeper cup mouthpiece than trumpet, lyrical and warm
    preset(
        7,
        "Cornet",
        "コルネット",
        GmFamily::Brass,
        2.91,
        0.32,
        0.0,
        (52, 91),
        wind(
            WindType::LipReed,
            false,
            0.07,
            0.72,
            -16.0,
            0.034,
            None,
            0.0,
            AdsrParams::new(0.028, 0.13, 0.88, 0.10),
            5.3,
            9.0,
            WindVoicing::new(
                1380.0,
                0.88,
                260.0,
                [(920.0, 1.3, 7.0), (2100.0, 2.2, 2.5), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 8: Bass Trombone — wide bore and large bell, commanding dark brassy pedal register
    preset(
        8,
        "Bass Trombone",
        "バス・トロンボーン",
        GmFamily::Brass,
        2.86,
        0.32,
        0.0,
        (29, 70),
        wind(
            WindType::LipReed,
            false,
            0.07,
            0.58,
            -20.0,
            0.050,
            None,
            0.0,
            AdsrParams::new(0.042, 0.16, 0.90, 0.12),
            4.3,
            5.0,
            WindVoicing::new(
                820.0,
                1.0,
                85.0,
                [(380.0, 1.3, 7.0), (960.0, 2.0, 4.0), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // 9: Euphonium — wide conical bore ("tenor tuba"), rich velvety singing brass warmth
    preset(
        9,
        "Euphonium",
        "ユーフォニアム",
        GmFamily::Brass,
        2.81,
        0.36,
        0.04,
        (34, 74),
        wind(
            WindType::LipReed,
            false,
            0.05,
            0.52,
            -14.0,
            0.044,
            None,
            0.0,
            AdsrParams::new(0.044, 0.15, 0.90, 0.13),
            4.8,
            8.0,
            WindVoicing::new(
                700.0,
                0.82,
                75.0,
                [(360.0, 1.4, 6.5), (900.0, 2.2, 1.5), (2000.0, 2.5, -3.0)],
            ),
        ),
    ),
    // 10: Wagner Tuba — horn mouthpiece on a wider conical bore, solemn dark noble voice
    preset(
        10,
        "Wagner Tuba",
        "ワーグナー・チューバ",
        GmFamily::Brass,
        2.95,
        0.42,
        0.06,
        (34, 72),
        wind(
            WindType::LipReed,
            false,
            0.05,
            0.48,
            -12.0,
            0.052,
            None,
            0.0,
            AdsrParams::new(0.058, 0.18, 0.90, 0.16),
            4.2,
            5.0,
            WindVoicing::new(
                580.0,
                0.90,
                70.0,
                [(320.0, 1.5, 6.5), (840.0, 2.2, -1.0), (1950.0, 2.5, -4.5)],
            ),
        ),
    ),
    // 11: French Horn Section — warm 4-voice stereo unison symphonic horns
    preset(
        11,
        "French Horn Section",
        "ホルン・セクション",
        GmFamily::Brass,
        3.49,
        0.46,
        0.18,
        (34, 77),
        SynthEngineKind::FormantSubtractive(SubParams {
            osc1_wave: Waveform::Saw,
            osc2_wave: Waveform::Triangle,
            osc2_semitones: 0.0,
            osc2_detune_cents: 6.0,
            osc2_level: 0.50,
            unison_voices: 4,
            unison_detune_cents: 10.5,
            stereo_spread: 0.68,
            sub_level: 0.12,
            noise_level: 0.02,
            filter_mode: SvfMode::LowPass,
            cutoff_hz: 560.0,
            resonance_q: 1.2,
            filter_env_amt: 1450.0,
            filter_env_decay: 0.48,
            keytrack: 0.55,
            formant: None,
            formant_mix: 0.0,
            pitch_env_semitones: -0.18,
            pitch_env_decay: 0.055,
            adsr: AdsrParams::new(0.068, 0.22, 0.88, 0.22),
            lfo_rate: 4.5,
            lfo_depth_cents: 5.0,
            lfo_filter_amt: 30.0,
        }),
    ),
    // 12: Orchestral Brass Fanfare — heroic bright 4-voice unison symphonic brass tutti
    preset(
        12,
        "Orchestral Brass Fanfare",
        "オーケストラ・ブラス (ファンファーレ)",
        GmFamily::Brass,
        2.28,
        0.42,
        0.22,
        (36, 88),
        SynthEngineKind::FormantSubtractive(SubParams {
            osc1_wave: Waveform::Saw,
            osc2_wave: Waveform::Pulse(0.36),
            osc2_semitones: 0.0,
            osc2_detune_cents: 8.0,
            osc2_level: 0.60,
            unison_voices: 4,
            unison_detune_cents: 13.0,
            stereo_spread: 0.76,
            sub_level: 0.18,
            noise_level: 0.035,
            filter_mode: SvfMode::LowPass,
            cutoff_hz: 1050.0,
            resonance_q: 1.6,
            filter_env_amt: 3400.0,
            filter_env_decay: 0.30,
            keytrack: 0.65,
            formant: None,
            formant_mix: 0.0,
            pitch_env_semitones: -0.22,
            pitch_env_decay: 0.035,
            adsr: AdsrParams::new(0.024, 0.18, 0.86, 0.16),
            lfo_rate: 5.0,
            lfo_depth_cents: 6.0,
            lfo_filter_amt: 45.0,
        }),
    ),
    // 13: Stopped Horn (gestopft) — hand-stopped bell, nasal metallic snarl via BrassMute
    preset(
        13,
        "Stopped Horn",
        "ストップド・ホルン (ゲシュトップフト)",
        GmFamily::Brass,
        11.72,
        0.38,
        0.04,
        (41, 77),
        wind(
            WindType::LipReed,
            false,
            0.10,
            0.86,
            -14.0,
            0.032,
            Some(FormantPreset::BrassMute),
            0.82,
            AdsrParams::new(0.032, 0.12, 0.84, 0.11),
            4.8,
            5.0,
            WindVoicing::new(
                1550.0,
                0.95,
                360.0,
                [(1350.0, 2.6, 8.5), (2750.0, 3.0, 4.5), (0.0, 1.0, 0.0)],
            ),
        ),
    ),
    // ---- Strings & Articulations (14..=21) ----
    // 14: Violin Section — 4-player ensemble with violin body scale
    preset(
        14,
        "Violin Section",
        "ヴァイオリン・セクション",
        GmFamily::Strings,
        2.02,
        0.44,
        0.20,
        (55, 98),
        bowed(
            0.64,
            0.76,
            0.055,
            0.0052,
            1.0,
            AdsrParams::new(0.095, 0.18, 0.90, 0.26),
            5.4,
            12.0,
        ),
    ),
    // 15: Viola Section — warm alto string ensemble with viola body scale
    preset(
        15,
        "Viola Section",
        "ヴィオラ・セクション",
        GmFamily::Strings,
        2.21,
        0.44,
        0.20,
        (48, 84),
        bowed(
            0.62,
            0.62,
            0.05,
            0.0055,
            0.82,
            AdsrParams::new(0.105, 0.18, 0.90, 0.28),
            5.0,
            10.5,
        ),
    ),
    // 16: Cello Section — rich singing tenor-bass string ensemble with cello body scale
    preset(
        16,
        "Cello Section",
        "チェロ・セクション",
        GmFamily::Strings,
        2.18,
        0.44,
        0.18,
        (36, 76),
        bowed(
            0.65,
            0.55,
            0.048,
            0.0050,
            0.37,
            AdsrParams::new(0.115, 0.20, 0.90, 0.30),
            4.8,
            9.5,
        ),
    ),
    // 17: Contrabass Section — deep symphonic bass string foundation
    preset(
        17,
        "Contrabass Section",
        "コントラバス・セクション",
        GmFamily::Strings,
        3.50,
        0.40,
        0.12,
        (24, 60),
        bowed(
            0.68,
            0.42,
            0.045,
            0.0042,
            0.22,
            AdsrParams::new(0.130, 0.22, 0.90, 0.32),
            4.2,
            6.5,
        ),
    ),
    // 18: Spiccato Strings — crisp off-the-string bouncing bow articulation
    preset(
        18,
        "Spiccato Strings",
        "スピッカート・ストリングス",
        GmFamily::Strings,
        10.03,
        0.34,
        0.16,
        (36, 96),
        bowed(
            0.80,
            0.78,
            0.13,
            0.0048,
            0.80,
            AdsrParams::new(0.020, 0.18, 0.25, 0.11),
            5.0,
            4.0,
        ),
    ),
    // 19: Strings Con Sordino — bridge-muted veil, soft bow pressure and hushed brilliance
    preset(
        19,
        "Strings Con Sordino",
        "弱音器付きストリングス",
        GmFamily::Strings,
        5.83,
        0.48,
        0.24,
        (36, 96),
        bowed(
            0.40,
            0.36,
            0.03,
            0.0062,
            0.76,
            AdsrParams::new(0.16, 0.24, 0.88, 0.36),
            4.9,
            9.0,
        ),
    ),
    // 20: Cello Pizzicato — deep woody fingerboard pizzicato with cello body resonances
    preset(
        20,
        "Cello Pizzicato",
        "チェロ・ピッツィカート",
        GmFamily::Strings,
        4.42,
        0.34,
        0.10,
        (36, 76),
        plucked(
            0.32,
            0.48,
            1.05,
            0.22,
            0.07,
            [(98.0, 2.8, 0.32), (185.0, 3.2, 0.28), (460.0, 2.4, 0.14)],
            0.72,
            0.38,
        ),
    ),
    // 21: Contrabass Pizzicato — booming symphonic double-bass pizzicato
    preset(
        21,
        "Contrabass Pizzicato",
        "コントラバス・ピッツィカート",
        GmFamily::Strings,
        5.83,
        0.34,
        0.06,
        (24, 60),
        plucked(
            0.35,
            0.38,
            1.55,
            0.20,
            0.08,
            [(62.0, 2.5, 0.34), (125.0, 2.9, 0.28), (285.0, 2.2, 0.14)],
            0.74,
            0.38,
        ),
    ),
    // ---- Orchestral Percussion (22..=27) ----
    // 22: Concert Bass Drum (gran cassa) — heavy felt beater on large symphonic drum
    preset(
        22,
        "Concert Bass Drum",
        "コンサート・バスドラム (グラン・カッサ)",
        GmFamily::Percussive,
        1.86,
        0.44,
        0.0,
        (24, 48),
        modal(CONCERT_BASS_DRUM_MODES, 0.28, 0.20, 2.6),
    ),
    // 23: Concert Snare Drum — tight orchestral head with crisp snare wire buzz
    preset(
        23,
        "Concert Snare Drum",
        "コンサート・スネアドラム",
        GmFamily::Percussive,
        3.88,
        0.34,
        0.0,
        (48, 76),
        modal(CONCERT_SNARE_MODES, 0.92, 0.72, 0.22),
    ),
    // 24: Tam-Tam (Orchestral Gong) — large bronze plate with slow shimmering wash
    preset(
        24,
        "Tam-Tam (Orchestral Gong)",
        "タムタム (ドラ)",
        GmFamily::Percussive,
        2.02,
        0.52,
        0.0,
        (28, 60),
        modal(TAM_TAM_MODES, 0.32, 0.26, 5.5),
    ),
    // 25: Crotales (Antique Cymbals) — pure crystalline cast-bronze tuned discs
    preset(
        25,
        "Crotales (Antique Cymbals)",
        "クロタル (アンティーク・シンバル)",
        GmFamily::ChromaticPercussion,
        1.87,
        0.48,
        0.0,
        (72, 108),
        modal(CROTALES_MODES, 0.95, 0.04, 3.8),
    ),
    // 26: Orchestral Chimes — symphonic tubular bells with long cathedral sustain
    preset(
        26,
        "Orchestral Chimes",
        "オーケストラ・チャイム",
        GmFamily::ChromaticPercussion,
        1.94,
        0.48,
        0.0,
        (48, 84),
        modal(ORCHESTRAL_CHIMES_MODES, 0.74, 0.06, 3.0),
    ),
    // 27: Orchestral Triangle — bent steel rod, silvery shimmering high-Q modes
    preset(
        27,
        "Orchestral Triangle",
        "トライアングル",
        GmFamily::ChromaticPercussion,
        3.63,
        0.46,
        0.0,
        (76, 108),
        modal(TRIANGLE_MODES, 1.0, 0.08, 2.4),
    ),
];
