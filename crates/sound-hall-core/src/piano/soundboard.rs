//! The shared soundboard: every string of the piano drives one bridge, and the board
//! radiates their summed force. Its response is a dense set of plate modes (≈1 every 14 Hz,
//! loss factor rising with frequency) seen from two microphone positions, built once per
//! sample rate and applied by FFT convolution. Also produces the pedal mechanism noises.

use crate::dsp::convolver::StereoConvolver;
use crate::dsp::filter::DcBlocker;
use crate::dsp::math::Rng;
use crate::dsp::radiator::{radiator_irs, ModeLayer, RadiatorIrs, RadiatorSpec};

/// Average magnitude of the force→pressure transfer: the board barely radiates below its
/// first modes (the lowest fundamentals are heard through their partials), is broadly flat
/// through the middle with a warm low-mid region, and rolls off in the top octaves.
pub fn radiation_target(f: f32) -> f32 {
    let x = (f / 100.0).powi(2);
    let lo = x / (1.0 + x);
    let hi = 1.0 / (1.0 + (f / 6000.0).powi(2)).sqrt();
    let air = 1.0 / (1.0 + (f / 9000.0).powi(4)).sqrt();
    let warm = 1.0 + 0.25 * (-(f / 260.0).ln().powi(2) / 0.6).exp();
    lo * hi * air * warm
}

/// Number of bridge regions with their own board response.
pub const REGIONS: usize = 4;

/// The piano soundboard as a radiating structure (see `dsp::radiator`): dense plate modes
/// (≈1 every 14 Hz), a denser, more damped layer for the rim, case and air cavity, and a
/// heavily overlapped layer for the board's near-field radiation, which keeps a single
/// note from falling into a deep notch. Strings, rim and radiation load the board heavily
/// in the bass, so the loss factor rises towards low frequencies as well as high ones.
///
/// It is one board: the same modes for every region, but each key drives the board at its
/// own point on the bridge, which excites every mode with a different weight. Region 0 is
/// the bass end of the bass bridge (the stiffer edge of the board, darker), region
/// `REGIONS − 1` the top of the treble bridge (its middle, brighter). The microphones see
/// the bass end slightly nearer the left one and the treble end nearer the right one.
pub fn board_spec() -> RadiatorSpec {
    const SPACING: f32 = 14.0;
    let layer = |spacing, eta_scale, weight| ModeLayer {
        spacing,
        eta_scale,
        weight,
    };
    RadiatorSpec {
        id: "piano-soundboard".to_string(),
        layers: vec![
            layer(SPACING, 1.0, 1.0),
            layer(SPACING / 3.0, 2.5, 0.45),
            layer(SPACING / 2.0, 10.0, 0.6),
        ],
        eta: [0.03, 0.03, 0.01],
        f_min: 40.0,
        target: radiation_target,
        seconds: 0.9,
        rho_floor: 0.3,
        rho_lift: 0.6,
        rho_corner: 300.0,
        regions: REGIONS,
        region_tilt: 0.24,
        region_spread: 0.22,
        region_lag: 0.00035,
        seed: 0x500B_0A2D,
        region_seed: 0x0B0A_2D00,
    }
}

/// The soundboard's (left, right) impulse responses for each bridge region.
pub fn soundboard_irs(sr: f32) -> RadiatorIrs {
    radiator_irs(&board_spec(), sr)
}

/// Shared soundboard with pedal-mechanism noises.
pub struct Soundboard {
    convs: Vec<StereoConvolver>,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    rng: Rng,
    sr: f32,
    noise_left: u32,
    noise_total: u32,
    noise_amp: f32,
    noise_k: f32,
    lp1: f32,
    lp2: f32,
}

impl Soundboard {
    pub fn new(sr: f32) -> Self {
        let irs = soundboard_irs(sr);
        Self {
            // Two regions per convolver: region `2k` on the left input, `2k + 1` on the
            // right, each heard at both microphones.
            convs: irs
                .chunks(2)
                .map(|pair| match pair {
                    [(al, ar), (bl, br)] => StereoConvolver::matrix(al, bl, ar, br),
                    [(al, ar)] => StereoConvolver::matrix(al, &[], ar, &[]),
                    _ => unreachable!(),
                })
                .collect(),
            dc_l: DcBlocker::with_cutoff(12.0, sr),
            dc_r: DcBlocker::with_cutoff(12.0, sr),
            rng: Rng::new(0x000F_EDA1),
            sr,
            noise_left: 0,
            noise_total: 1,
            noise_amp: 0.0,
            noise_k: 0.0,
            lp1: 0.0,
            lp2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        for c in &mut self.convs {
            c.reset();
        }
        self.dc_l.reset();
        self.dc_r.reset();
        self.rng = Rng::new(0x000F_EDA1);
        self.noise_left = 0;
        self.lp1 = 0.0;
        self.lp2 = 0.0;
    }

    /// Sustain pedal moved: the damper rail lifts (soft thud) or drops back onto the strings
    /// (a firmer thud). The noise is fed through the board like any other excitation.
    pub fn pedal(&mut self, down: bool) {
        self.noise_total = (if down { 0.07 } else { 0.05 } * self.sr) as u32;
        self.noise_left = self.noise_total;
        self.noise_amp = if down { 0.006 } else { 0.009 };
        let fc = if down { 110.0 } else { 160.0 };
        self.noise_k = 1.0 - (-2.0 * core::f32::consts::PI * fc / self.sr).exp();
    }

    /// Bridge-force buses, one per bridge region, in; radiated sound out.
    #[inline]
    pub fn process(&mut self, bus: &[f32; REGIONS]) -> (f32, f32) {
        let mut n = 0.0;
        if self.noise_left > 0 {
            let ph = 1.0 - self.noise_left as f32 / self.noise_total as f32;
            let env = (core::f32::consts::PI * ph).sin() * (1.0 - ph);
            let x = self.rng.next_f32_bipolar();
            self.lp1 += self.noise_k * (x - self.lp1);
            self.lp2 += self.noise_k * (self.lp1 - self.lp2);
            n = self.lp2 * env * self.noise_amp;
            self.noise_left -= 1;
        }
        let (mut l, mut r) = (0.0, 0.0);
        let mut x = *bus;
        // Pedal noise enters through the middle of the board.
        x[REGIONS / 2] += n;
        for (k, c) in self.convs.iter_mut().enumerate() {
            let a = x[2 * k];
            let b = x.get(2 * k + 1).copied().unwrap_or(0.0);
            let (yl, yr) = c.process(a, b);
            l += yl;
            r += yr;
        }
        (self.dc_l.process(l), self.dc_r.process(r))
    }
}
