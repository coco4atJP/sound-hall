use sound_hall_core::dsp::envelope::AdsrParams;
use sound_hall_core::dsp::oscillator::{PolyBlepOsc, Waveform};
use sound_hall_core::synth::patch::{FmAlgorithm, FmOperator, FmParams};
use sound_hall_core::synth::voice::Voice;
use sound_hall_core::{get_preset, SynthEngineKind};

/// Peak amplitude at an exact DFT bin in a coherent frame.
fn amplitude(samples: &[f32], bin: usize) -> f64 {
    let n = samples.len() as f64;
    let step = std::f64::consts::TAU * bin as f64 / n;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &x) in samples.iter().enumerate() {
        let (s, c) = (i as f64 * step).sin_cos();
        re += x as f64 * c;
        im += x as f64 * s;
    }
    2.0 * re.hypot(im) / n
}

/// Project a coherent frame onto the intended partials. The residual includes
/// folded overtones, DC, drift and numerical noise. Powers are relative to the
/// actual tone so attenuating everything cannot make this test pass.
fn spurious_db(samples: &[f32], bins: &[usize]) -> f64 {
    let n = samples.len() as f64;
    let power = samples.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / n;
    assert!(power > 0.001, "missing tone, power {power}");
    let in_band = bins
        .iter()
        .map(|&bin| 0.5 * amplitude(samples, bin).powi(2))
        .sum::<f64>();
    10.0 * (1.0 - in_band / power).max(1e-14).log10()
}

#[test]
fn oscillator_energy_is_confined_to_real_harmonics() {
    const N: usize = 4096;
    for f in [89, 417, 961] {
        let dt = f as f32 / N as f32;
        let bins = (f..N / 2).step_by(f).collect::<Vec<_>>();
        for wave in [
            Waveform::Triangle,
            Waveform::Saw,
            Waveform::Square,
            Waveform::Pulse(0.25),
        ] {
            let mut osc = PolyBlepOsc::new(7);
            let v = (0..N)
                .map(|_| osc.next_sample(wave, dt))
                .collect::<Vec<_>>();
            let db = spurious_db(&v, &bins);
            eprintln!("osc {wave:?} F0 {f}/4096 spur {db:.2} dB");
            assert!(db < -62.0);
            if f == 89 {
                // Preserve the odd harmonic series (including its brightness)
                // rather than passing the test with only a sine.
                let ratio = amplitude(&v, 3 * f) / amplitude(&v, f);
                let expected = if wave == Waveform::Triangle {
                    1.0 / 9.0
                } else {
                    1.0 / 3.0
                };
                assert!((ratio - expected).abs() < 0.001, "{wave:?}: {ratio}");
            }
        }
    }
}

#[test]
fn pm_sidebands_above_nyquist_do_not_fold_into_the_mix() {
    // 1536 Hz carrier, 10272 Hz modulator at 48 kHz. ±1 and ±2 are in
    // band, ±3.. fold back at full rate. A light carrier keeps the
    // output stage inside its linear range so this tests the operator bank.
    let mut preset = *get_preset(5);
    preset.gain = 1.0;
    let op = |hz: f32, level: f32| FmOperator {
        fixed_hz: hz,
        ..FmOperator::new(1.0, 0.0, level, 0.5, 1.0, 0.0)
    };
    preset.patch = SynthEngineKind::Fm4Op(FmParams {
        algorithm: FmAlgorithm::Dual2x2,
        ops: [
            op(1536.0, 0.5),
            op(10272.0, 0.8),
            op(0.0, 0.0),
            op(0.0, 0.0),
        ],
        feedback: 0.0,
        adsr: AdsrParams::new(0.001, 0.1, 1.0, 0.1),
        vibrato_rate: 0.0,
        vibrato_depth_cents: 0.0,
    });
    let mut voice = Voice::new(0, 60, 127, &preset, 48_000.0, 1, 0.0, 0.0);
    let v = (0..1000)
        .map(|_| voice.render_sample(48_000.0, 1.0, 0.0, 1.0).0)
        .skip(500)
        .collect::<Vec<_>>();
    let db = spurious_db(&v, &[16, 91, 123, 198, 230]);
    eprintln!("FM spur {db:.2} dB");
    assert!(db < -55.0);
    // At modulation index 0.8*pi, the first two sideband pairs carry
    // most of the energy. Suppressing the modulation must fail this test.
    for bin in [91, 123, 198] {
        assert!(amplitude(&v, bin) > 0.1, "sideband {bin} was lost");
    }
}

#[test]
fn ultrasonic_second_oscillator_cannot_form_a_false_tone() {
    // Four octaves above C6 lies above Nyquist at 22.05 kHz, but is a
    // valid, audible component at 48 kHz. Keep C6 itself in both renders.
    let render = |sr: f32, level| {
        let mut preset = *get_preset(81);
        let SynthEngineKind::FormantSubtractive(ref mut p) = preset.patch else {
            unreachable!()
        };
        p.osc2_level = level;
        p.osc2_wave = Waveform::Sine;
        p.osc2_semitones = 48.0;
        p.cutoff_hz = 20_000.0;
        let mut voice = Voice::new(0, 84, 112, &preset, sr, 1, 0.0, 0.0);
        (0..2000)
            .map(|_| voice.render_sample(sr, 1.0, 0.0, 1.0).0)
            .collect::<Vec<_>>()
    };
    let low = render(22_050.0, 1.0);
    assert!(low.iter().any(|s| s.abs() > 0.01));
    assert!(low == render(22_050.0, 0.0));
    assert!(render(48_000.0, 1.0) != render(48_000.0, 0.0));
}

#[test]
fn slow_plucked_release_survives_zero_crossings() {
    let mut preset = *get_preset(24);
    let SynthEngineKind::PluckedString(ref mut p) = preset.patch else {
        unreachable!()
    };
    p.release_damping = 2.0;
    let mut voice = Voice::new(0, 60, 112, &preset, 48_000.0, 2, 0.0, 0.0);
    let peak = |voice: &mut Voice| {
        (0..4800)
            .map(|_| voice.render_sample(48_000.0, 1.0, 0.0, 1.0).0.abs())
            .fold(0.0, f32::max)
    };
    assert!(peak(&mut voice) > 0.01);
    voice.release();
    for _ in 0..12_000 {
        voice.render_sample(48_000.0, 1.0, 0.0, 1.0);
    }
    assert!(
        peak(&mut voice) > 0.001,
        "guitar stopped ringing after 250 ms"
    );
}

#[test]
fn timbre_controls_live_cutoff_and_pm_depth_without_touching_parallel_carriers() {
    let sr = 48_000.0;
    let render = |fm: Option<FmAlgorithm>, multiplier: Option<f32>| {
        let mut patch = *get_preset(if fm.is_some() { 5 } else { 81 });
        patch.gain = 1.0;
        let envelope = AdsrParams::new(0.005, 0.01, 1.0, 0.1);
        match &mut patch.patch {
            SynthEngineKind::Fm4Op(p) => {
                p.algorithm = fm.unwrap();
                p.adsr = envelope;
                p.vibrato_depth_cents = 0.0;
                p.feedback = 0.08;
                p.ops = [1.0, 4.0, 2.0, 7.0]
                    .map(|ratio| FmOperator::new(ratio, 0.0, 0.2, 0.1, 1.0, 0.0));
            }
            SynthEngineKind::FormantSubtractive(p) => {
                p.adsr = envelope;
                p.osc1_wave = Waveform::Saw;
                p.osc2_level = 0.0;
                p.sub_level = 0.0;
                p.unison_voices = 1;
                p.cutoff_hz = 1200.0;
                p.filter_env_amt = 0.0;
                p.keytrack = 0.0;
                p.lfo_filter_amt = 0.0;
                p.lfo_depth_cents = 0.0;
                p.resonance_q = 0.7;
            }
            _ => unreachable!(),
        }
        let mut voice = Voice::new(0, 69, 127, &patch, sr, 1, 0.0, 0.0);
        // Control arrives after the attack, on the already sounding voice.
        for _ in 0..1200 {
            voice.render_sample(sr, 1.0, 0.0, 1.0);
        }
        if let Some(x) = multiplier {
            voice.set_timbre(x);
        }
        (0..3600)
            .map(|_| voice.render_sample(sr, 1.0, 0.0, 1.0).0)
            .skip(2400)
            .collect::<Vec<_>>()
    };
    // A4 lies in bin 11. The fifth harmonic (2.2 kHz) is a first-order
    // sideband for the 4:1 modulator and a native partial of the saw.
    for routing in [None, Some(FmAlgorithm::Dual2x2)] {
        let dark = render(routing, Some(0.125));
        let bright = render(routing, Some(2.0));
        assert!(amplitude(&bright, 55) > amplitude(&dark, 55) * 5.0);
        assert!(amplitude(&bright, 11) > 0.04);
        assert!(render(routing, None) == render(routing, Some(1.0)));
        assert!(render(routing, None) == render(routing, Some(f32::NAN)));
        assert!(render(routing, Some(16.0)) == render(routing, Some(64.0)));
        assert!(render(routing, Some(0.0)) == render(routing, Some(1.0 / 16.0)));
    }
    for routing in [
        FmAlgorithm::Stack4,
        FmAlgorithm::ThreeToOne,
        FmAlgorithm::Parallel,
    ] {
        let fixed = render(Some(routing), Some(0.25)) == render(Some(routing), Some(2.0));
        assert_eq!(fixed, routing == FmAlgorithm::Parallel);
    }
}

#[test]
fn upright_bass_attack_does_not_click_on_the_first_loop_boundary() {
    use sound_hall_core::get_bank_preset;
    for sr in [44_100.0, 48_000.0, 96_000.0] {
        for key in [28, 33, 38, 43] {
            let mut bass = Voice::new(1, key, 94, get_bank_preset(3, 8), sr, 12, 0.0, 0.0);
            let hz = 440.0 * 2f32.powf((f32::from(key) - 69.0) / 12.0);
            let period = (sr / hz).round() as usize;
            let x = (0..period * 2)
                .map(|_| bass.render_sample(sr, 1.0, 0.0, 1.0).0)
                .collect::<Vec<_>>();
            let peak = x.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
            let jump = x[period - 3..period + 4]
                .windows(2)
                .map(|x| (x[1] - x[0]).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                peak > 0.01 && jump < 0.09 * peak,
                "sr {sr}, key {key}, jump {jump}, peak {peak}"
            );
        }
    }
}
