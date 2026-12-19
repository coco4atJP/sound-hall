use sound_hall_core::{
    all_bank_presets, get_bank_preset, get_preset,
    synth::design::{edit_patch, parameters, validate_patch},
    MasterDynamics, SoundHallEngine, SynthEngineKind,
};
use std::collections::HashSet;

#[test]
fn every_preset_round_trips_its_published_parameters() {
    for p in all_bank_presets() {
        validate_patch(p).unwrap_or_else(|e| panic!("{}/{} {}: {e}", p.bank, p.program, p.name_en));
        let settings = parameters(p);
        let mut copy = *p;
        let mut keys = HashSet::new();
        for param in &settings {
            assert!(keys.insert(param.key.as_str()));
            if !param.choices.is_empty() {
                assert!(param.discrete);
                assert_eq!(param.min, 0.0);
                assert_eq!(param.max, (param.choices.len() - 1) as f32);
            }
            edit_patch(&mut copy, &param.key, param.value).unwrap();
        }
        assert_eq!(parameters(&copy), settings);
    }
}

#[test]
fn changes_are_atomic_and_engine_specific() {
    let mut patch = *get_preset(81);
    let original = parameters(&patch);
    for (key, value) in [
        ("gain", f32::NAN),
        ("cutoff_hz", f32::INFINITY),
        ("attack", -1.0),
        ("osc1_wave", 1.5),
        ("osc2_wave", 7.0),
        ("op2.level", 1.2),
    ] {
        assert!(edit_patch(&mut patch, key, value).is_err());
        assert_eq!(parameters(&patch), original);
    }
    edit_patch(&mut patch, "osc1_wave", 4.0).unwrap();
    edit_patch(&mut patch, "osc1_width", 0.19).unwrap();
    edit_patch(&mut patch, "formant", 7.0).unwrap();
    edit_patch(&mut patch, "formant2.hz", 856.0).unwrap();
    validate_patch(&patch).unwrap();
    assert_eq!(parameters(get_preset(81)), original);
    let mut e = SoundHallEngine::new(16_000.0);
    assert!(e.set_patch(9, patch).is_err());
    assert!(e.set_patch(16, patch).is_err());
    e.set_patch(1, patch).unwrap();
    let accepted = parameters(e.channel_patch(1).unwrap());
    patch.gain = f32::NAN;
    assert!(e.set_patch(1, patch).is_err());
    assert_eq!(parameters(e.channel_patch(1).unwrap()), accepted);
    e.clear_patch(1);
    assert_eq!(parameters(e.channel_patch(1).unwrap()), original);
    assert!(e.channel_patch(9).is_none());
}

fn render(e: &mut SoundHallEngine, n: usize) -> Vec<f32> {
    let mut y = vec![0.0; 2 * n];
    e.render_stereo(&mut y);
    assert!(y.iter().all(|s| s.is_finite()));
    y
}

fn energy(data: &[f32]) -> f32 {
    data.iter().map(|x| x * x).sum()
}

#[test]
fn patches_affect_the_audio_and_reset_on_program_change() {
    let mut e = SoundHallEngine::new(16_000.0);
    e.set_chorus_mix(0.0);
    e.set_reverb_mix(0.0);
    let mut patch = *get_preset(5);
    e.set_patch(1, patch).unwrap();
    e.note_on(1, 60, 92);
    let default = render(&mut e, 3400);
    e.reset();
    edit_patch(&mut patch, "op1.ratio", 1.25).unwrap();
    e.set_patch(1, patch).unwrap();
    e.note_on(1, 60, 92);
    let changed = render(&mut e, 3400);
    let delta = changed
        .iter()
        .zip(&default)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>();
    assert!(delta > 0.1 * energy(&default));
    e.all_sound_off();
    e.program_change(1, 5);
    e.note_on(1, 60, 92);
    assert_eq!(render(&mut e, 3400), default);
}

#[test]
fn changing_piano_patch_does_not_restrike_previous_voice() {
    let mut e = SoundHallEngine::new(16_000.0);
    e.set_chorus_mix(0.0);
    e.set_reverb_mix(0.0);
    let mut patch = *get_bank_preset(3, 0);
    assert!(matches!(patch.patch, SynthEngineKind::HammeredString(_)));
    e.set_patch(2, patch).unwrap();
    e.note_on(2, 62, 101);
    let first = render(&mut e, 3200);
    edit_patch(&mut patch, "gain", 0.0).unwrap();
    e.set_patch(2, patch).unwrap();
    e.note_on(2, 62, 101);
    let out = render(&mut e, 16_000);
    assert!(energy(&out[28_000..]) < energy(&first) * 1e-5);
}

#[test]
fn reset_replays_a_seeded_performance_with_the_same_effects() {
    let mut e = SoundHallEngine::new(16_000.0);
    e.set_master_gain(0.64);
    e.set_master_dynamics(MasterDynamics::Transparent);
    e.set_chorus_mix(0.5);
    e.set_reverb_mix(0.32);
    let play = |e: &mut SoundHallEngine| {
        e.control_change(0, 64, 127);
        e.control_change(0, 10, 37);
        e.control_change(1, 93, 111);
        e.set_patch(1, *get_preset(24)).unwrap();
        e.note_on(0, 52, 88);
        e.note_on(1, 68, 104);
        e.note_on(9, 42, 71);
        render(e, 5377)
    };
    let a = play(&mut e);
    e.reset();
    assert_eq!(e.channel_patch(1).unwrap().program, 0);
    assert_eq!(e.master_dynamics(), MasterDynamics::Transparent);
    assert_eq!(e.master_gain(), 0.64);
    let b = play(&mut e);
    assert!(energy(&b) > 0.001);
    assert_eq!(a.iter().zip(&b).position(|(x, y)| x != y), None);
}

#[test]
fn initial_mix_applies_before_the_first_attack() {
    let mut e = SoundHallEngine::new(16_000.0);
    for (channel, program, key) in [(0, 0, 62), (1, 24, 57), (2, 5, 64), (9, 0, 51)] {
        e.reset();
        e.program_change(channel, program);
        e.control_change(channel, 7, 0);
        e.control_change(channel, 64, 127);
        e.note_on(channel, key, 106);
        assert_eq!(energy(&render(&mut e, 1024)), 0.0, "program {program}");
        e.reset();
        e.program_change(channel, program);
        e.control_change(channel, 10, 0);
        e.control_change(channel, 91, 0);
        e.control_change(channel, 93, 0);
        e.control_change(channel, 64, 127);
        e.note_on(channel, key, 106);
        let y = render(&mut e, 4096);
        let right_power = y.iter().skip(1).step_by(2).map(|x| x * x).sum::<f32>();
        assert!(energy(&y) > 0.001);
        assert!(
            right_power < 1e-9,
            "program {program} leaked power {right_power}"
        );
    }
}

#[test]
fn controller_sends_change_held_voices() {
    let mut e = SoundHallEngine::new(16_000.0);
    e.set_chorus_mix(0.9);
    e.set_reverb_mix(0.9);
    let mut play = |cc, value| {
        e.reset();
        e.program_change(0, 16);
        e.control_change(0, 91, 0);
        e.control_change(0, 93, 0);
        e.note_on(0, 60, 100);
        render(&mut e, 1000);
        e.control_change(0, cc, value);
        render(&mut e, 5000)
    };
    let dry = play(91, 0);
    for cc in [91, 93] {
        let wet = play(cc, 127);
        let difference = dry
            .iter()
            .zip(wet)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>();
        assert!(
            difference > 0.0001 * energy(&dry),
            "CC{cc} did not affect the held voice"
        );
    }
}

#[test]
fn changing_body_for_the_next_note_preserves_a_ringing_string() {
    let mut e = SoundHallEngine::new(16_000.0);
    let mut play = |change| {
        e.reset();
        e.set_chorus_mix(0.0);
        e.set_reverb_mix(0.0);
        e.program_change(0, 24);
        e.note_on(0, 57, 102);
        render(&mut e, 1679);
        if change {
            let mut patch = *get_preset(40);
            edit_patch(&mut patch, "gain", 0.0).unwrap();
            e.set_patch(0, patch).unwrap();
            e.note_on(0, 72, 95);
        }
        render(&mut e, 3061)
    };
    let unchanged = play(false);
    let changed = play(true);
    assert!(energy(&unchanged) > 0.01);
    assert_eq!(
        unchanged.iter().zip(changed).position(|(a, b)| *a != b),
        None
    );
}
