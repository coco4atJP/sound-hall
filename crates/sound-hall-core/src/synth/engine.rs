use crate::dsp::convolver::StereoConvolver;
use crate::dsp::effects::{HallReverb, MasterCompressor, MasterLimiter, StereoChorus};
use crate::dsp::filter::{SvfFilter, SvfMode};
use crate::dsp::math::equal_power_pan;
use crate::dsp::radiator::{radiator_irs, BodyColor, BodyKind};
use crate::midi::event::MidiEvent;
use crate::piano::soundboard::REGIONS as BOARD_REGIONS;
use crate::piano::{Soundboard, SympatheticStrings};
use crate::presets::{get_bank_preset, get_drum_patch};

use super::channel::ChannelState;
use super::design::validate_patch;
use super::drum::DrumVoice;
use super::patch::PresetMetadata;
use super::voice::Voice;

const SQRT2: f32 = core::f32::consts::SQRT_2;
/// Default user-facing master gain.
const DEFAULT_MASTER_GAIN: f32 = 0.85;
/// Fixed mix-bus headroom (-7 dB) so dense arrangements only touch the limiter on peaks.
const BUS_HEADROOM: f32 = 0.45;
// --- Issue #11: master dynamics modes & limiter metering (keep changes local) ---
/// Default mix-bus headroom in dB, clamped range for the manual setter.
const BUS_HEADROOM_MIN_DB: f32 = -24.0;
const BUS_HEADROOM_MAX_DB: f32 = 0.0;
/// Default limiter ceiling in dBFS, clamped range for the manual setter.
const LIMITER_CEILING_MIN_DB: f32 = -12.0;
const LIMITER_CEILING_MAX_DB: f32 = 0.0;
/// Transparent mode: more headroom (-12 dB) and a lower ceiling (-1.0 dBFS) so the limiter
/// rarely engages and the mix keeps its natural dynamics (quieter output by design).
const TRANSPARENT_HEADROOM_DB: f32 = -12.0;
const TRANSPARENT_CEILING_DB: f32 = -1.0;
/// Limiter gain below this counts as engaged for `limiter_active_fraction` (~0.009 dB).
const LIMITER_ACTIVE_GAIN: f32 = 0.999;

#[inline]
fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
fn linear_to_db(linear: f32) -> f32 {
    20.0 * linear.max(1e-12).log10()
}

/// Master-bus dynamics character.
///
/// [`MasterDynamics::LimiterOnly`] is the default and preserves the historical master
/// chain exactly (headroom 0.45 ≈ -7 dB, ceiling 0.944 ≈ -0.5 dBFS, no compressor).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MasterDynamics {
    /// Wider headroom (-12 dB) and ceiling (-1.0 dBFS), no compressor: the limiter rarely
    /// engages, preserving dynamics at the cost of a quieter output.
    Transparent,
    /// Gentle stereo-linked compressor (-13 dBFS, 2:1, 6 dB knee, 10 ms attack / 150 ms
    /// release, no makeup gain) before the legacy headroom (-7 dB) and limiter (-0.5 dBFS).
    Gentle,
    /// Legacy master chain: -7 dB headroom, -0.5 dBFS look-ahead limiter, no compressor.
    #[default]
    LimiterOnly,
}
// --- end Issue #11 constants/type ---
/// Channel gain smoothing time constant (seconds) — removes zipper noise on CC 7/10/11.
const CHANNEL_SMOOTH_SEC: f32 = 0.008;
/// Subsonic master high-pass corner (Hz): removes DC and inaudible rumble that eats headroom.
const MASTER_HPF_HZ: f32 = 18.0;
/// Bridge motion picked up by the undamped (sympathetic) strings.
const SYMPATHETIC_SEND: f32 = 0.0018;
/// Output level of the shared piano soundboard.
const BOARD_GAIN: f32 = 1.0;

/// A channel's instrument body: the radiation field its strings drive (see `dsp::radiator`).
struct ChannelBody {
    kind: BodyKind,
    input: (f32, f32),
    conv: StereoConvolver,
    /// Light saturation/compression of the radiated body output.
    color: BodyColor,
    /// Samples left until the body has stopped ringing.
    active: u32,
    tail: u32,
    rev: f32,
    cho: f32,
    /// One-pole low-pass carrying the body's coherent low end (complementary in power to
    /// the radiator, whose mode field fades in above `BODY_CROSSOVER_HZ`).
    lp_k: f32,
    lp_l: f32,
    lp_r: f32,
}

/// Below this the body radiates as one breathing volume (coherent, smooth); above it the
/// irregular, direction-dependent mode field of `dsp::radiator` takes over.
const BODY_CROSSOVER_HZ: f32 = 350.0;

impl ChannelBody {
    fn new(kind: BodyKind, sr: f32) -> Self {
        let spec = kind.spec();
        let irs = radiator_irs(&spec, sr);
        let (l, r) = &irs[0];
        Self {
            kind,
            input: (0.0, 0.0),
            conv: StereoConvolver::new(l, r),
            color: BodyColor::new(kind),
            active: 0,
            tail: l.len() as u32 + StereoConvolver::latency() as u32,
            rev: 0.3,
            cho: 0.0,
            lp_k: 1.0 - (-2.0 * core::f32::consts::PI * BODY_CROSSOVER_HZ / sr).exp(),
            lp_l: 0.0,
            lp_r: 0.0,
        }
    }

    #[inline]
    fn process(&mut self) -> (f32, f32) {
        let (xl, xr) = std::mem::take(&mut self.input);
        self.lp_l += self.lp_k * (xl - self.lp_l);
        self.lp_r += self.lp_k * (xr - self.lp_r);
        let (wl, wr) = self.conv.process(xl, xr);
        self.color.process(wl + self.lp_l, wr + self.lp_r)
    }
}

/// CC16 models stage depth as the balance of direct to diffuse sound.
/// Leave the shared room field undisturbed. At the back desk the direct
/// pressure is halved and a gentle high shelf softens close-mic transients.
/// Each channel, including its body, shares one filter. The collective
/// piano board has its own, driven by the contributing players' mean depth.
#[derive(Clone, Copy, Debug, Default)]
struct Stage {
    low: [f32; 2],
}

impl Stage {
    #[inline]
    fn direct(&mut self, signal: [f32; 2], depth: f32, k: f32) -> [f32; 2] {
        if depth <= 1e-6 {
            self.low = signal;
            return signal;
        }
        let level = 1.0 / (1.0 + depth);
        let shade = 0.55 * depth;
        let mut out = signal;
        for (s, low) in out.iter_mut().zip(&mut self.low) {
            *low = crate::dsp::math::flush_denormal(*low + k * (*s - *low));
            *s = (*s + shade * (*low - *s)) * level;
        }
        out
    }
}

/// Smoothed output gains (pan law × volume × expression) and timbre.
#[derive(Clone, Copy, Debug)]
struct ChannelMix {
    gain_l: f32,
    gain_r: f32,
    timbre: f32,
    target_timbre: f32,
    depth: f32,
    target_depth: f32,
    target_l: f32,
    target_r: f32,
}

impl ChannelMix {
    fn from_state(ch: &ChannelState) -> Self {
        let mut m = Self {
            gain_l: 0.0,
            gain_r: 0.0,
            timbre: ch.timbre,
            target_timbre: ch.timbre,
            depth: ch.depth,
            target_depth: ch.depth,
            target_l: 0.0,
            target_r: 0.0,
        };
        m.retarget(ch);
        m.gain_l = m.target_l;
        m.gain_r = m.target_r;
        m
    }

    fn retarget(&mut self, ch: &ChannelState) {
        let (pan_l, pan_r) = equal_power_pan(ch.pan);
        self.target_timbre = ch.timbre;
        self.target_depth = ch.depth;
        let level = ch.level();
        self.target_l = pan_l * SQRT2 * level;
        self.target_r = pan_r * SQRT2 * level;
    }

    #[inline]
    fn tick(&mut self, k: f32) {
        self.timbre += (self.target_timbre - self.timbre) * k;
        self.depth += (self.target_depth - self.depth) * k;
        self.gain_l += (self.target_l - self.gain_l) * k;
        self.gain_r += (self.target_r - self.gain_r) * k;
    }
}

/// Zero-sample physical modeling & hybrid General MIDI synthesis engine.
pub struct SoundHallEngine {
    sample_rate: f32,
    max_voices: usize,
    channels: [ChannelState; 16],
    patches: [Option<PresetMetadata>; 16],
    // A re-strike must not resurrect the previous version of an edited piano.
    patch_age: [u64; 16],
    explicit_reverb: [bool; 16],
    explicit_chorus: [bool; 16],
    mix: [ChannelMix; 16],
    stage: [Stage; 16],
    board_stage: Stage,
    board_depth: f32,
    stage_k: f32,
    smooth_k: f32,
    voices: Vec<Voice>,
    drums: Vec<DrumVoice>,
    chorus: StereoChorus,
    reverb: HallReverb,
    /// Shared piano soundboard and the strings that ring in sympathy with it.
    board: Soundboard,
    sympathetic: SympatheticStrings,
    /// Samples the soundboard keeps running after its last input (its decay time).
    board_active: u32,
    /// Reverb/chorus sends of the soundboard output (signal-weighted from its voices).
    board_rev: f32,
    board_cho: f32,
    /// Left/right shares of the board's drive (signal-weighted pan of its voices).
    board_pan_l: f32,
    board_pan_r: f32,
    /// A program change can leave the previous body's strings and tail sounding.
    bodies: [Vec<ChannelBody>; 16],
    /// Whether any channel playing an acoustic piano has its sustain pedal down.
    piano_pedal: bool,
    hpf_l: SvfFilter,
    hpf_r: SvfFilter,
    limiter: MasterLimiter,
    master_gain: f32,
    // --- Issue #11: master dynamics modes & limiter metering ---
    master_dynamics: MasterDynamics,
    /// Linear mix-bus headroom before the master HPF/compressor/limiter.
    bus_headroom: f32,
    /// Gentle stereo-linked compressor; only runs in [`MasterDynamics::Gentle`].
    compressor: MasterCompressor,
    /// Limiter activity statistics since the last stats reset.
    limiter_min_gain: f32,
    limiter_active_frames: u64,
    limiter_total_frames: u64,
    // --- end Issue #11 ---
    age_counter: u64,
}

impl SoundHallEngine {
    /// Creates a new engine with default 64-voice polyphony.
    pub fn new(sample_rate: f32) -> Self {
        Self::with_polyphony(sample_rate, 64)
    }

    /// Creates a new engine with configurable sample rate and maximum polyphony.
    pub fn with_polyphony(sample_rate: f32, max_voices: usize) -> Self {
        let sr = if sample_rate.is_finite() {
            sample_rate.clamp(8000.0, 192_000.0)
        } else {
            44100.0
        };
        let max_voices = max_voices.clamp(4, 256);
        let channels: [ChannelState; 16] = core::array::from_fn(|i| ChannelState::new(i as u8));
        let mix = core::array::from_fn(|i| ChannelMix::from_state(&channels[i]));
        Self {
            sample_rate: sr,
            max_voices,
            channels,
            patches: [None; 16],
            patch_age: [0; 16],
            explicit_reverb: [false; 16],
            explicit_chorus: [false; 16],
            mix,
            stage: [Stage::default(); 16],
            board_stage: Stage::default(),
            board_depth: 0.0,
            stage_k: 1.0 - (-core::f32::consts::TAU * 2400.0 / sr).exp(),
            smooth_k: 1.0 - (-1.0 / (CHANNEL_SMOOTH_SEC * sr)).exp(),
            voices: Vec::with_capacity(max_voices),
            drums: Vec::with_capacity(32),
            chorus: StereoChorus::new(sr),
            reverb: HallReverb::new(sr),
            board: Soundboard::new(sr),
            sympathetic: SympatheticStrings::new(sr),
            board_active: 0,
            board_rev: 0.3,
            board_cho: 0.0,
            board_pan_l: 0.5,
            board_pan_r: 0.5,
            bodies: core::array::from_fn(|_| Vec::new()),
            piano_pedal: false,
            hpf_l: SvfFilter::new(),
            hpf_r: SvfFilter::new(),
            limiter: MasterLimiter::new(sr),
            master_gain: DEFAULT_MASTER_GAIN,
            // --- Issue #11: defaults preserve the historical master chain exactly ---
            master_dynamics: MasterDynamics::LimiterOnly,
            bus_headroom: BUS_HEADROOM,
            compressor: MasterCompressor::gentle(sr),
            limiter_min_gain: 1.0,
            limiter_active_frames: 0,
            limiter_total_frames: 0,
            // --- end Issue #11 ---
            age_counter: 1,
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    pub fn max_voices(&self) -> usize {
        self.max_voices
    }

    pub fn set_master_gain(&mut self, gain: f32) {
        self.master_gain = if gain.is_finite() {
            gain.clamp(0.0, 2.5)
        } else {
            DEFAULT_MASTER_GAIN
        };
    }

    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }

    // --- Issue #11: master dynamics modes & fine A/B controls ---
    /// Selects the master dynamics mode and applies its headroom/ceiling values.
    ///
    /// A later [`Self::set_bus_headroom_db`] or [`Self::set_limiter_ceiling_db`] call
    /// overrides the chosen mode's headroom or ceiling until the next mode change, while
    /// the dynamics mode itself (e.g. whether the Gentle compressor runs) stays unchanged.
    pub fn set_master_dynamics(&mut self, mode: MasterDynamics) {
        self.master_dynamics = mode;
        match mode {
            MasterDynamics::Transparent => {
                self.bus_headroom = db_to_linear(TRANSPARENT_HEADROOM_DB);
                self.limiter
                    .set_ceiling(db_to_linear(TRANSPARENT_CEILING_DB));
            }
            MasterDynamics::Gentle => {
                self.bus_headroom = BUS_HEADROOM;
                self.limiter.set_ceiling(MasterLimiter::CEILING);
                self.compressor.reset();
            }
            MasterDynamics::LimiterOnly => {
                self.bus_headroom = BUS_HEADROOM;
                self.limiter.set_ceiling(MasterLimiter::CEILING);
            }
        }
    }

    /// Currently selected master dynamics mode (default: [`MasterDynamics::LimiterOnly`]).
    pub fn master_dynamics(&self) -> MasterDynamics {
        self.master_dynamics
    }

    /// Sets the mix-bus headroom in dB, clamped to `-24..=0`.
    ///
    /// Non-finite input restores the exact legacy default: linear gain `0.45`
    /// (≈ `-6.94 dB`, nominally `-7 dB`). Overrides the current mode's headroom value
    /// while keeping its dynamics mode.
    pub fn set_bus_headroom_db(&mut self, db: f32) {
        self.bus_headroom = if db.is_finite() {
            db_to_linear(db.clamp(BUS_HEADROOM_MIN_DB, BUS_HEADROOM_MAX_DB))
        } else {
            BUS_HEADROOM
        };
    }

    /// Current mix-bus headroom in dB. The default legacy gain `0.45` reads ≈ `-6.94 dB`.
    pub fn bus_headroom_db(&self) -> f32 {
        linear_to_db(self.bus_headroom)
    }

    /// Sets the limiter ceiling in dBFS, clamped to `-12..=0`.
    ///
    /// Non-finite input restores the exact legacy default [`MasterLimiter::CEILING`]
    /// (`0.944` ≈ `-0.50 dBFS`). Overrides the current mode's ceiling value while keeping
    /// its dynamics mode.
    pub fn set_limiter_ceiling_db(&mut self, db: f32) {
        self.limiter.set_ceiling(if db.is_finite() {
            db_to_linear(db.clamp(LIMITER_CEILING_MIN_DB, LIMITER_CEILING_MAX_DB))
        } else {
            MasterLimiter::CEILING
        });
    }

    /// Current limiter ceiling in dBFS. The default `0.944` reads ≈ `-0.50 dBFS`.
    pub fn limiter_ceiling_db(&self) -> f32 {
        linear_to_db(self.limiter.ceiling())
    }
    // --- end Issue #11 master dynamics controls ---

    /// Rebuild the stage response off the real-time audio path, before playback.
    /// This discards the previous room's tail. Size 0.1..=0.96, damping 0..=0.95.
    pub fn set_room(&mut self, size: f32, damp: f32) {
        self.reverb.set_room(size, damp);
    }

    pub fn room_size(&self) -> f32 {
        self.reverb.size()
    }

    pub fn room_damp(&self) -> f32 {
        self.reverb.damp()
    }

    pub fn set_reverb_mix(&mut self, mix: f32) {
        self.reverb.set_mix(mix);
    }

    pub fn reverb_mix(&self) -> f32 {
        self.reverb.mix()
    }

    pub fn set_chorus_mix(&mut self, mix: f32) {
        self.chorus.set_mix(mix);
    }

    pub fn chorus_mix(&self) -> f32 {
        self.chorus.mix()
    }

    pub fn channel_state(&self, channel: u8) -> &ChannelState {
        &self.channels[(channel & 0x0F) as usize]
    }

    /// Patch for the next melodic note. Channel 9 is reserved for percussion.
    pub fn channel_patch(&self, channel: u8) -> Option<&PresetMetadata> {
        let i = channel as usize;
        let ch = self.channels.get(i)?;
        if ch.is_drum {
            return None;
        }
        Some(
            self.patches[i]
                .as_ref()
                .unwrap_or_else(|| get_bank_preset(ch.bank_msb, ch.program)),
        )
    }

    /// Install an independent copy for subsequent notes. Sounding notes keep
    /// their original voice parameters. A program change or reset removes the
    /// override. On error both the override and the MIDI state stay unchanged.
    pub fn set_patch(&mut self, channel: u8, patch: PresetMetadata) -> Result<(), String> {
        let i = channel as usize;
        if i >= self.channels.len() || self.channels[i].is_drum {
            return Err(format!(
                "patch requires a melodic channel (0..=15 except 9), got {channel}"
            ));
        }
        validate_patch(&patch)?;
        self.channels[i].bank_msb = patch.bank;
        self.channels[i].program = patch.program;
        self.patches[i] = Some(patch);
        self.patch_age[i] = self.age_counter;
        Ok(())
    }

    /// Return to the bank and program selected on this channel.
    pub fn clear_patch(&mut self, channel: u8) {
        let i = channel as usize;
        if i < self.patches.len() && self.patches[i].take().is_some() {
            self.patch_age[i] = self.age_counter;
        }
    }

    pub fn active_voice_count(&self) -> usize {
        self.voices.iter().filter(|v| !v.is_finished()).count()
            + self.drums.iter().filter(|d| !d.is_finished()).count()
    }

    /// Triggers a Note On event (velocity 0 is treated as Note Off per MIDI spec).
    pub fn note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        let ch_idx = (channel & 0x0F) as usize;
        let note = note & 0x7F;
        if velocity == 0 {
            self.note_off(channel, note);
            return;
        }

        self.age_counter = self.age_counter.wrapping_add(1);
        let age = self.age_counter;

        let Some(preset) = self.channel_patch(ch_idx as u8).copied() else {
            let patch = get_drum_patch(note);
            if patch.choke_group != 0 {
                for d in &mut self.drums {
                    if d.choke_group == patch.choke_group && !d.is_finished() {
                        d.choke();
                    }
                }
            }
            self.ensure_voice_headroom();
            self.drums
                .push(DrumVoice::new(patch, velocity, self.sample_rate, age));
            return;
        };

        // Same (channel, note) again: a piano hammer re-strikes its still-ringing strings
        // only when the channel is still on the same piano program; other instruments fade
        // the old voice out under the new one.
        let mut restruck = false;
        for v in &mut self.voices {
            if v.channel == ch_idx as u8 && v.note == note && !v.is_finished() && !v.stealing {
                if v.is_piano()
                    && v.bank == preset.bank
                    && v.program == preset.program
                    && v.age > self.patch_age[ch_idx]
                    && !restruck
                {
                    v.age = age;
                    v.restrike(velocity);
                    restruck = true;
                } else {
                    v.retrigger();
                }
            }
        }
        if restruck {
            return;
        }

        self.ensure_voice_headroom();

        let ch = &self.channels[ch_idx];
        let mut voice = Voice::new(
            ch_idx as u8,
            note,
            velocity,
            &preset,
            self.sample_rate,
            age,
            ch.reverb_send,
            ch.chorus_send,
        );
        if self.explicit_reverb[ch_idx] {
            voice.reverb_send = ch.reverb_send;
        }
        if self.explicit_chorus[ch_idx] {
            voice.chorus_send = ch.chorus_send;
        }
        // Share exactly the resolution used by BodyKind::spec and its IR cache.
        if let Some(BodyKind::Bowed(scale)) = &mut voice.body {
            *scale = (*scale * 100.0).round() / 100.0;
        }
        if let Some(kind) = voice.body {
            let bodies = &mut self.bodies[ch_idx];
            // Keep the common single-body path cached, but never replace the
            // convolver of a ringing instrument with a different one.
            bodies.retain(|b| b.kind == kind || b.active > 0);
            let slot = bodies
                .iter()
                .position(|b| b.kind == kind)
                .unwrap_or_else(|| {
                    bodies.push(ChannelBody::new(kind, self.sample_rate));
                    bodies.len() - 1
                });
            let body = &mut bodies[slot];
            body.active = body.tail;
            body.rev = voice.reverb_send;
            body.cho = voice.chorus_send;
        }
        self.voices.push(voice);
    }

    /// Triggers a Note Off event (respects Sustain Pedal CC 64).
    pub fn note_off(&mut self, channel: u8, note: u8) {
        let ch_idx = (channel & 0x0F) as usize;
        let note = note & 0x7F;
        if self.channels[ch_idx].is_drum {
            return;
        }
        let sustain_held = self.channels[ch_idx].sustain;
        for v in &mut self.voices {
            if v.channel == ch_idx as u8 && v.note == note && !v.is_finished() && !v.stealing {
                if sustain_held {
                    v.sustained = true;
                } else {
                    v.release();
                }
            }
        }
    }

    pub fn program_change(&mut self, channel: u8, program: u8) {
        let ch_idx = (channel & 0x0F) as usize;
        self.clear_patch(ch_idx as u8);
        self.channels[ch_idx].program = program & 0x7F;
    }

    /// Bank Select (CC 0) followed by Program Change: selects any preset, e.g. one from the
    /// 和楽器 bank (`bank = 1`).
    pub fn select_bank_program(&mut self, channel: u8, bank: u8, program: u8) {
        self.control_change(channel, 0, bank);
        self.program_change(channel, program);
    }

    /// Smooth an audible change, but start an idle channel at the requested
    /// gain and pan. Otherwise a muted track leaks the start of its first note.
    fn update_mix(&mut self, i: usize) {
        let audible = if self.channels[i].is_drum {
            self.drums.iter().any(|d| !d.is_finished())
        } else {
            self.voices
                .iter()
                .any(|v| v.channel as usize == i && !v.is_finished())
        };
        if audible {
            self.mix[i].retarget(&self.channels[i]);
        } else {
            self.mix[i] = ChannelMix::from_state(&self.channels[i]);
        }
    }

    pub fn control_change(&mut self, channel: u8, cc: u8, value: u8) {
        let ch_idx = (channel & 0x0F) as usize;
        match cc {
            91 => self.explicit_reverb[ch_idx] = true,
            93 => self.explicit_chorus[ch_idx] = true,
            120 => {
                // All Sound Off on channel
                self.voices.retain(|v| v.channel != ch_idx as u8);
                if self.channels[ch_idx].is_drum {
                    self.drums.clear();
                }
                return;
            }
            121 => {
                // Reset All Controllers also releases any sustained pedal notes on channel
                self.channels[ch_idx].reset_controllers();
                self.update_mix(ch_idx);
                for v in &mut self.voices {
                    if v.channel == ch_idx as u8 && v.sustained && !v.is_finished() {
                        v.release();
                    }
                }
                return;
            }
            123..=127 => {
                // All Notes Off on channel
                self.channels[ch_idx].sustain = false;
                for v in &mut self.voices {
                    if v.channel == ch_idx as u8 && !v.is_finished() {
                        v.release();
                    }
                }
                return;
            }
            _ => {}
        }

        let pedal = self.channels[ch_idx].apply_cc(cc, value);
        if matches!(cc, 7 | 10 | 11 | 16 | 74) {
            self.update_mix(ch_idx);
        }
        if let Some(false) = pedal {
            // Sustain pedal released: release all sustained notes on this channel
            for v in &mut self.voices {
                if v.channel == ch_idx as u8 && v.sustained && !v.is_finished() {
                    v.release();
                }
            }
        }
    }

    pub fn pitch_bend(&mut self, channel: u8, value_14bit: u16) {
        let ch_idx = (channel & 0x0F) as usize;
        self.channels[ch_idx].set_pitch_bend_14bit(value_14bit);
    }

    pub fn handle_event(&mut self, event: &MidiEvent) {
        match *event {
            MidiEvent::NoteOn {
                channel,
                note,
                velocity,
            } => self.note_on(channel, note, velocity),
            MidiEvent::NoteOff { channel, note } => self.note_off(channel, note),
            MidiEvent::ProgramChange { channel, program } => self.program_change(channel, program),
            MidiEvent::ControlChange { channel, cc, value } => {
                self.control_change(channel, cc, value)
            }
            MidiEvent::PitchBend {
                channel,
                value_14bit,
            } => self.pitch_bend(channel, value_14bit),
            MidiEvent::AllNotesOff { channel } => self.control_change(channel, 123, 0),
            MidiEvent::AllSoundOff { channel } => self.control_change(channel, 120, 0),
        }
    }

    pub fn all_notes_off(&mut self) {
        for ch in &mut self.channels {
            ch.sustain = false;
        }
        for v in &mut self.voices {
            if !v.is_finished() {
                v.release();
            }
        }
    }

    /// Silences all voices and resets effect tails. Limiter metering statistics are kept;
    /// they are cleared only by [`Self::reset_limiter_stats`] or [`Self::reset`].
    pub fn all_sound_off(&mut self) {
        self.voices.clear();
        self.drums.clear();
        self.chorus.reset();
        self.reverb.reset();
        self.board.reset();
        self.stage.fill(Stage::default());
        self.board_stage = Stage::default();
        self.board_depth = 0.0;
        self.sympathetic.reset();
        self.board_active = 0;
        self.board_pan_l = 0.5;
        self.board_pan_r = 0.5;
        self.board_rev = 0.3;
        self.board_cho = 0.0;
        for b in self.bodies.iter_mut().flatten() {
            b.conv.reset();
            b.active = 0;
            b.lp_l = 0.0;
            b.lp_r = 0.0;
        }
        self.hpf_l.reset();
        self.hpf_r.reset();
        self.compressor.reset();
        self.limiter.reset();
    }

    /// Full engine reset: silences voices, resets controllers/effects and clears limiter
    /// activity statistics.
    pub fn reset(&mut self) {
        self.all_sound_off();
        self.age_counter = 1;
        self.piano_pedal = false;
        self.patches.fill(None);
        self.patch_age.fill(0);
        self.explicit_reverb.fill(false);
        self.explicit_chorus.fill(false);
        for (i, ch) in self.channels.iter_mut().enumerate() {
            *ch = ChannelState::new(i as u8);
            self.mix[i] = ChannelMix::from_state(ch);
        }
        self.reset_limiter_stats();
    }

    /// Current master limiter gain (1.0 = not limiting); useful for metering.
    pub fn limiter_gain(&self) -> f32 {
        self.limiter.gain()
    }

    // --- Issue #11: limiter activity metering ---
    /// Lowest master limiter gain observed since the last stats reset (`1.0` = never
    /// limited). Updated once per rendered frame after the limiter.
    pub fn limiter_min_gain(&self) -> f32 {
        self.limiter_min_gain
    }

    /// Fraction (`0.0..=1.0`) of rendered frames whose master limiter gain was below
    /// `0.999` (≈ 0.009 dB of gain reduction) since the last stats reset. Returns `0.0`
    /// before any frames have been rendered.
    pub fn limiter_active_fraction(&self) -> f32 {
        if self.limiter_total_frames == 0 {
            0.0
        } else {
            (self.limiter_active_frames as f64 / self.limiter_total_frames as f64) as f32
        }
    }

    /// Clears limiter activity statistics (`limiter_min_gain` returns to `1.0` and
    /// `limiter_active_fraction` to `0.0`) without touching voices, effects or limiter
    /// state. Normal rendering never clears statistics; [`Self::reset`] also clears them.
    pub fn reset_limiter_stats(&mut self) {
        self.limiter_min_gain = 1.0;
        self.limiter_active_frames = 0;
        self.limiter_total_frames = 0;
    }
    // --- end Issue #11 limiter metering ---

    fn ensure_voice_headroom(&mut self) {
        self.voices.retain(|v| !v.is_finished());
        self.drums.retain(|d| !d.is_finished());

        let total = self.voices.len() + self.drums.len();
        if total < self.max_voices {
            return;
        }

        // First try stealing the oldest releasing melodic voice
        if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_releasing() && !v.stealing)
            .min_by_key(|(_, v)| v.age)
        {
            self.voices[idx].force_steal();
        } else if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.stealing)
            .min_by(|(_, a), (_, b)| {
                a.estimated_level()
                    .total_cmp(&b.estimated_level())
                    .then_with(|| a.age.cmp(&b.age))
            })
        {
            self.voices[idx].force_steal();
        } else if !self.drums.is_empty() {
            if let Some((idx, _)) = self.drums.iter().enumerate().min_by_key(|(_, d)| d.age) {
                self.drums.swap_remove(idx);
            }
        }

        // Hard cap if oversaturated by rapid events in same sample block
        if self.voices.len() + self.drums.len() >= self.max_voices + 8 {
            if let Some((idx, _)) = self.voices.iter().enumerate().min_by_key(|(_, v)| v.age) {
                self.voices.swap_remove(idx);
            }
        }
    }

    /// Renders stereo interleaved `[L0, R0, L1, R1, ...]` samples.
    pub fn render_stereo(&mut self, out_interleaved: &mut [f32]) {
        self.update_piano_pedal();
        for frame in out_interleaved.as_chunks_mut::<2>().0 {
            let (l, r) = self.render_frame();
            frame[0] = l;
            frame[1] = r;
        }
        self.prune_finished();
    }

    /// Renders stereo planar `(left, right)` buffers of matching frame count.
    pub fn render_planar(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        self.update_piano_pedal();
        for i in 0..frames {
            let (l, r) = self.render_frame();
            left[i] = l;
            right[i] = r;
        }
        self.prune_finished();
    }

    /// Sustain pedal and damper state of the piano: which strings are free to ring in
    /// sympathy, and the pedal mechanism's own noise.
    fn update_piano_pedal(&mut self) {
        let pedal_channel = self.channels.iter().enumerate().find_map(|(i, ch)| {
            if !ch.sustain || ch.level() == 0.0 {
                return None;
            }
            let preset = self.channel_patch(i as u8)?;
            (preset.has_string_resonance() && preset.gain > 0.0).then_some(i)
        });
        let pedal = pedal_channel.is_some();
        if pedal != self.piano_pedal {
            self.piano_pedal = pedal;
            // A pedal can be the very first excitation. Route it through the
            // same pan and effects as the notes that follow it.
            if self.board_active == 0 {
                if let Some(i) = pedal_channel {
                    let ch = &self.channels[i];
                    (self.board_pan_l, self.board_pan_r) = equal_power_pan(ch.pan);
                    self.board_rev = ch.reverb_send;
                    self.board_depth = ch.depth;
                    self.board_cho = ch.chorus_send;
                }
            }
            if self.board_active > 0 || pedal {
                self.board.pedal(pedal);
                self.board_active = self.board_active.max(self.board_tail());
            }
        }
        let mut sounding = [false; 128];
        for v in &self.voices {
            if v.board_send > 0.0 && !v.is_finished() {
                sounding[v.note as usize & 0x7F] = true;
            }
        }
        for note in 21u8..=108 {
            let free = (pedal || note > 88) && !sounding[note as usize];
            self.sympathetic.set_undamped(note, free);
        }
    }

    fn board_tail(&self) -> u32 {
        (1.5 * self.sample_rate) as u32
    }

    #[inline]
    fn render_frame(&mut self) -> (f32, f32) {
        let sr = self.sample_rate;
        let k = self.smooth_k;
        for m in &mut self.mix {
            m.tick(k);
        }

        let mut direct = [[0.0_f32; 2]; 16];
        let mut board_depth_w = 0.0_f32;
        let mut dry_l = 0.0_f32;
        let mut dry_r = 0.0_f32;
        let mut cho_in_l = 0.0_f32;
        let mut cho_in_r = 0.0_f32;
        let mut rev_in_l = 0.0_f32;
        let mut rev_in_r = 0.0_f32;
        let mut board_bus = [0.0_f32; BOARD_REGIONS];
        let mut board_l = 0.0_f32;
        let mut board_r = 0.0_f32;
        let mut board_wl = 0.0_f32;
        let mut board_wr = 0.0_f32;
        let mut board_w = 0.0_f32;
        let mut board_rev_w = 0.0_f32;
        let mut board_cho_w = 0.0_f32;

        for voice in &mut self.voices {
            if voice.is_finished() {
                continue;
            }
            let c = voice.channel as usize;
            let ch = &self.channels[c];
            // Explicit CC 91/93 override preset defaults, including zero. Smooth
            // automation over held voices without retriggering their envelopes.
            if self.explicit_reverb[c] {
                voice.reverb_send += (ch.reverb_send - voice.reverb_send) * k;
            }
            if self.explicit_chorus[c] {
                voice.chorus_send += (ch.chorus_send - voice.chorus_send) * k;
            }
            voice.set_timbre(self.mix[c].timbre);
            let (vl, vr) = voice.render_sample(sr, ch.pitch_bend_ratio(), ch.mod_wheel, 1.0);
            let mix = &self.mix[c];
            let mut sl = vl * mix.gain_l;
            let mut sr_out = vr * mix.gain_r;

            if voice.board_send > 0.0 {
                // Piano strings drive the shared soundboard through the bridge
                let send = voice.board_send;
                board_l += sl * send;
                board_r += sr_out * send;
                // Cross-fade between the two nearest bridge regions.
                let x = voice.board_pos * (BOARD_REGIONS - 1) as f32;
                let i = (x as usize).min(BOARD_REGIONS - 2);
                let t = x - i as f32;
                let (w0, w1) = ((1.0 - t).sqrt(), t.sqrt());
                // The board is driven in mono; its output is panned afterwards.
                let m = 0.5 * (sl + sr_out) * send;
                board_bus[i] += m * w0;
                board_bus[i + 1] += m * w1;
                board_wl += sl.abs() * send;
                board_wr += sr_out.abs() * send;
                let w = (sl.abs() + sr_out.abs()) * send;
                board_w += w;
                board_depth_w += w * mix.depth;
                board_rev_w += w * voice.reverb_send;
                board_cho_w += w * voice.chorus_send;
                sl *= 1.0 - send;
                sr_out *= 1.0 - send;
            }
            if let Some(body) = voice
                .body
                .and_then(|kind| self.bodies[c].iter_mut().find(|b| b.kind == kind))
            {
                let a = voice.body_send;
                body.input.0 += sl * a;
                body.input.1 += sr_out * a;
                body.active = body.tail;
                // Below the crossover the two paths add back up to the original sound.
                sl *= 1.0 - a;
                sr_out *= 1.0 - a;
            }

            direct[c][0] += sl;
            direct[c][1] += sr_out;
            cho_in_l += sl * voice.chorus_send;
            cho_in_r += sr_out * voice.chorus_send;
            rev_in_l += sl * voice.reverb_send;
            rev_in_r += sr_out * voice.reverb_send;
        }

        if board_w > 0.0 {
            // A fresh board starts at the authored position and sends. Average
            // subsequent changes over 25 ms to avoid following individual cycles.
            let k = if self.board_active == 0 {
                1.0
            } else {
                40.0 / sr
            };
            self.board_active = self.board_tail();
            self.board_depth += (board_depth_w / board_w - self.board_depth) * k;
            self.board_rev += (board_rev_w / board_w - self.board_rev) * k;
            self.board_cho += (board_cho_w / board_w - self.board_cho) * k;
            self.board_pan_l += (board_wl / board_w - self.board_pan_l) * k;
            self.board_pan_r += (board_wr / board_w - self.board_pan_r) * k;
        }
        if self.board_active > 0 {
            self.board_active -= 1;
            // Undamped strings pick up the bridge motion and ring at their own pitch
            let (sym_l, sym_r) = self
                .sympathetic
                .process((board_l + board_r) * 0.5 * SYMPATHETIC_SEND);
            // The sympathetic strings span the whole bridge.
            let share = 1.0 / (BOARD_REGIONS as f32).sqrt();
            for b in &mut board_bus {
                *b += 0.5 * (sym_l + sym_r) * share;
            }
            let (bl, br) = self.board.process(&board_bus);
            // Restore the playing channels' panning (exact for a single amplitude pan).
            let (pl, pr) = (self.board_pan_l, self.board_pan_r);
            let norm = 2.0 / (pl + pr).max(1e-9);
            let (bl, br) = (bl * BOARD_GAIN * pl * norm, br * BOARD_GAIN * pr * norm);
            [dry_l, dry_r] = self
                .board_stage
                .direct([bl, br], self.board_depth, self.stage_k);
            rev_in_l += bl * self.board_rev;
            rev_in_r += br * self.board_rev;
            cho_in_l += bl * self.board_cho;
            cho_in_r += br * self.board_cho;
        }

        for (c, bodies) in self.bodies.iter_mut().enumerate() {
            for body in bodies {
                if body.active == 0 {
                    continue;
                }
                body.active -= 1;
                if self.explicit_reverb[c] {
                    body.rev += (self.channels[c].reverb_send - body.rev) * k;
                }
                if self.explicit_chorus[c] {
                    body.cho += (self.channels[c].chorus_send - body.cho) * k;
                }
                let (bl, br) = body.process();
                direct[c][0] += bl;
                direct[c][1] += br;
                rev_in_l += bl * body.rev;
                rev_in_r += br * body.rev;
                cho_in_l += bl * body.cho;
                cho_in_r += br * body.cho;
            }
        }
        let drum_ch = &self.channels[9];
        let drum_mix = &self.mix[9];
        for drum in &mut self.drums {
            if drum.is_finished() {
                continue;
            }
            let d = drum.render_sample(sr);
            // Keep each drum's stereo placement inside the smoothed kit pan.
            let (pan_l, pan_r) = drum.pan_gains(0.5);
            let sl = d * pan_l * drum_mix.gain_l * SQRT2;
            let sr_out = d * pan_r * drum_mix.gain_r * SQRT2;

            direct[9][0] += sl;
            direct[9][1] += sr_out;
            let rev_amt = drum_ch.reverb_send * 0.65 * drum.reverb_scale;
            rev_in_l += sl * rev_amt;
            rev_in_r += sr_out * rev_amt;
        }

        for ((stage, channel), input) in self.stage.iter_mut().zip(&self.mix).zip(direct) {
            let [l, r] = stage.direct(input, channel.depth, self.stage_k);
            dry_l += l;
            dry_r += r;
        }

        let (cho_l, cho_r) = self.chorus.process(cho_in_l, cho_in_r, sr);
        let (rev_l, rev_r) = self.reverb.process_send(rev_in_l, rev_in_r);

        let bus = self.master_gain * self.bus_headroom;
        let mix_l = (dry_l + cho_l + rev_l) * bus;
        let mix_r = (dry_r + cho_r + rev_r) * bus;

        let hp_l = self
            .hpf_l
            .process(mix_l, MASTER_HPF_HZ, 0.707, sr, SvfMode::HighPass);
        let hp_r = self
            .hpf_r
            .process(mix_r, MASTER_HPF_HZ, 0.707, sr, SvfMode::HighPass);

        // --- Issue #11: optional Gentle compressor + limiter activity metering ---
        let (pre_l, pre_r) = if self.master_dynamics == MasterDynamics::Gentle {
            self.compressor.process(hp_l, hp_r)
        } else {
            (hp_l, hp_r)
        };
        let (out_l, out_r) = self.limiter.process(pre_l, pre_r);
        let gain = self.limiter.gain();
        if gain < self.limiter_min_gain {
            self.limiter_min_gain = gain;
        }
        self.limiter_total_frames += 1;
        if gain < LIMITER_ACTIVE_GAIN {
            self.limiter_active_frames += 1;
        }
        (out_l, out_r)
        // --- end Issue #11 render additions ---
    }

    fn prune_finished(&mut self) {
        self.voices.retain(|v| !v.is_finished());
        self.drums.retain(|d| !d.is_finished());
    }
}
