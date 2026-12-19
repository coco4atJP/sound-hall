//! The bow model is measured before the room, pan law and final dynamics.
use sound_hall_core::{get_preset, orchestra_presets, synth::voice::Voice, PresetMetadata};

fn voice(patch: &PresetMetadata, sr: f32, age: u64) -> Voice {
    Voice::new(0, 67, 86, patch, sr, age, 0.0, 0.0)
}

fn block(voice: &mut Voice, sr: f32, seconds: f32) -> Vec<(f32, f32)> {
    (0..(seconds * sr).round() as usize)
        .map(|_| voice.render_sample(sr, 1.0, 0.0, 1.0))
        .collect()
}

fn energy(wave: &[(f32, f32)]) -> f32 {
    wave.iter().map(|(l, r)| l * l + r * r).sum()
}

#[test]
fn release_carries_the_phrase_and_finishes_at_the_written_time() {
    let sr = 24000.0;
    for (preset, seconds) in [
        (get_preset(40), 0.16),
        (get_preset(42), 0.20),
        (&orchestra_presets()[14], 0.26),
        (get_preset(49), 0.42),
    ] {
        let (mut start, mut middle) = (0.0, 0.0);
        for age in 1..=4 {
            let mut v = voice(preset, sr, age);
            block(&mut v, sr, 0.65);
            v.release();
            let tail = block(&mut v, sr, seconds);
            let n = tail.len() / 10;
            start += energy(&tail[..2 * n]);
            middle += energy(&tail[4 * n..6 * n]);
            assert_eq!(energy(&block(&mut v, sr, 0.01)[4..]), 0.0);
            assert!(v.is_finished());
        }
        // At half release a quadratic fade retains about a quarter
        // of the amplitude. A duplicated envelope used to leave ~1/16.
        let ratio = (middle / start).sqrt();
        assert!((0.13..0.56).contains(&ratio), "{}: {ratio}", preset.name_en);
    }
}

#[test]
fn held_bow_changes_harmonics_without_restarting() {
    let sr = 24000.0;
    let mut v = voice(&orchestra_presets()[14], sr, 12);
    block(&mut v, sr, 0.6);
    let mut brightness = |timbre| {
        v.set_timbre(timbre);
        let y = block(&mut v, sr, 0.7);
        let y = &y[2400..];
        let slope = y
            .windows(2)
            .map(|w| (w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2))
            .sum::<f32>();
        slope / energy(y)
    };
    let soft = brightness(1.0 / 16.0);
    let bright = brightness(16.0);
    assert!(bright > 1.5 * soft, "bright {bright} soft {soft}");
}

#[test]
fn section_bow_changes_are_reproducible_and_stereo() {
    let sr = 16000.0;
    let patch = &orchestra_presets()[14];
    let perform = |age| block(&mut voice(patch, sr, age), sr, 4.0);
    let take = perform(5);
    assert_eq!(take, perform(5));
    assert_ne!(take, perform(6));
    let side = take.iter().map(|(l, r)| (l - r).powi(2)).sum::<f32>() / (2.0 * energy(&take));
    assert!((0.01..0.3).contains(&side), "side fraction {side}");
    // No silent holes when a new stroke begins.
    for slice in take[4000..].as_chunks::<1600>().0 {
        assert!(energy(slice) > 1e-3);
    }
}
