use sound_hall_core::{
    session::{is_session, parse_session},
    MidiEvent, MidiSequencer, SoundHallEngine, SynthEngineKind,
};

#[test]
fn a_shared_tempo_map_integrates_across_ramps_and_steps() {
    let s = parse_session(
        "# timing\nsession 1
tempo 0 60
tempo 4 120 ramp
tempo 6 90
end 9
track a 0 0:5
note 0 7 C4 97
track b 1 3:11 bend_range=12
curve bend 0=-1200 4=1200
note 4 3 F#4 88",
    )
    .unwrap();
    let ramp = 4.0 * f64::ln(2.0);
    assert!((s.song.duration_secs - ramp - 3.0).abs() < 1e-9);
    let mut last_t = 0.0;
    let mut offs = 0;
    for e in &s.song.events {
        match e.event {
            MidiEvent::NoteOn {
                channel: 1,
                note: 66,
                ..
            } => assert!((e.time_sec - ramp).abs() < 1e-9),
            MidiEvent::NoteOff { .. } => {
                assert!((e.time_sec - ramp - 1.0 - 2.0 / 3.0).abs() < 1e-9);
                offs += 1;
            }
            MidiEvent::PitchBend { value_14bit, .. } => {
                assert!(e.time_sec - last_t <= 0.004001);
                last_t = e.time_sec;
                let beat = 4.0 * (e.time_sec / 4.0).exp_m1();
                assert!((value_14bit as f64 - 4096.0 * beat).abs() < 1.001);
            }
            _ => {}
        }
    }
    assert_eq!(offs, 2);
    assert!((last_t - ramp).abs() < 1e-9);
}

#[test]
fn clips_reuse_notes_across_channels_and_touch_without_cutting_off_retriggers() {
    let score = "session 1
clip sparkle 1
note 0 1 F#4,Bb4 80 # two notes
track echo 1 0:5
patch op2.ratio=2.125
play sparkle 0 stretch=0.5 transpose=-12 velocity=0.75 repeat=2
track wood 2 0:12
play sparkle 4";
    assert!(is_session(score));
    assert!(!is_session("tempo 120\nc4"));
    let mut session = parse_session(score).unwrap();
    assert!(session.solo("typo").is_err());
    session.solo("echo").unwrap();
    let (song, patches) = session.into_playback();
    let SynthEngineKind::Fm4Op(p) = patches[1].unwrap().patch else {
        panic!()
    };
    assert_eq!(p.ops[1].ratio, 2.125);
    assert_eq!(song.events.len(), 8);
    assert_eq!(song.duration_secs, 2.5);
    assert_eq!(
        song.events[0].event,
        MidiEvent::NoteOn {
            channel: 1,
            note: 54,
            velocity: 60
        }
    );
    assert_eq!(
        song.events[1].event,
        MidiEvent::NoteOn {
            channel: 1,
            note: 58,
            velocity: 60
        }
    );
    assert_eq!(
        song.events[2].event,
        MidiEvent::NoteOff {
            channel: 1,
            note: 54
        }
    );
    assert_eq!(song.events[4].event, song.events[0].event);
    assert_eq!(song.events[2].time_sec, song.events[4].time_sec);
}

#[test]
fn authoring_errors_are_local_and_bounded() {
    for line in [
        "track b 0 0:0",
        "track a 1 1:1",
        "track kit 9 0:1",
        "track x 1 3:79",
        "patch cutoff_hz=NaN",
        "patch op2.level=1 op2.level=2",
        "patch op2.level=inf",
        "play missing 1",
        "step sustain 0=80",
        "curve sustain 0=127 4=0",
        "curve volume 1=12 0=14",
        "curve expression 0=0 100000=127",
        "curve pan 0=0 1=128",
        "step bend 1=201",
        "note 0 1 G#9 60",
        "note 1 1 128 20",
        "note 2 1 C4 128",
        "note 2 1 C4 0",
        "note 0 -1 C4 1",
        "note 0 1 C4 100",
        "note 0 1 音 64",
        "patch foo=3",
    ] {
        let score = format!("session 1\ntrack a 0 0:5\nnote 0 1 C4 90\n{line}");
        assert_eq!(parse_session(&score).unwrap_err().line, 4, "{line}");
    }
    let many = "note 0 1 C4 97\n".repeat(36);
    let bomb = format!("session 1\nclip a 1\n{many}track t 0 0:0\nplay a 0 repeat=4096");
    assert!(parse_session(&bomb)
        .unwrap_err()
        .message
        .contains("too many"));
    assert!(
        parse_session("session 1\ntrack x 0 0:5\npatch algorithm=3\ncurve timbre 0=0 2=127")
            .is_err()
    );
}

#[test]
fn held_notes_respond_to_timbre_without_retriggering() {
    for program in [5, 40, 48, 56, 61, 73, 81] {
        let render = |timbre: u8| {
            let score=format!("session 1\ntrack x 0 0:{program} reverb=0 chorus=0\nstep timbre 0=64 0.25={timbre}\nnote 0 1 G3 110");
            let song = parse_session(&score).unwrap().song;
            let mut engine = SoundHallEngine::new(16_000.0);
            let y = MidiSequencer::render_to_buffer(&song, &mut engine, 0.2);
            let expected = if timbre == 0 { 0.0625 } else { 1.0 };
            assert_eq!(engine.channel_state(0).timbre, expected);
            engine.control_change(0, 121, 0);
            assert_eq!(engine.channel_state(0).timbre, 1.0);
            y
        };
        let a = render(64);
        let b = render(0);
        assert_eq!(&a[..4000], &b[..4000]);
        let diff: f32 = a[5000..]
            .iter()
            .zip(&b[5000..])
            .map(|(x, y)| (x - y).powi(2))
            .sum();
        assert!(diff > 0.01, "program {program}, {diff}");
    }
}

#[test]
fn examples_parse_with_the_expected_instruments() {
    let digital = parse_session(include_str!("../../../examples/phase_garden.shp")).unwrap();
    assert_eq!(digital.tracks.len(), 6);
    assert_eq!(digital.patches.iter().flatten().count(), 5);
    let s = parse_session(include_str!("../../../examples/harbor_lights.shp")).unwrap();
    assert_eq!(s.tracks.len(), 7);
    assert_eq!(s.tracks.iter().map(|t| t.notes).sum::<usize>(), 604);
    assert_eq!(s.patches.iter().flatten().count(), 3);
    assert!((s.song.duration_secs - 38.335).abs() < 0.001);
}

#[test]
fn stage_setback_changes_the_direct_sound_and_preserves_the_hall_field() {
    fn render(depth: u8, wet: f32) -> Vec<f32> {
        let score =
            format!("session 1\ntrack near 0 0:5 depth={depth} reverb=85 chorus=0\nnote 0 1 D4 95");
        let s = parse_session(&score).unwrap();
        let mut engine = SoundHallEngine::new(16000.0);
        engine.set_reverb_mix(wet);
        let out = MidiSequencer::render_to_buffer(&s.song, &mut engine, 1.0);
        assert_eq!(engine.channel_state(0).depth, depth as f32 / 127.0);
        engine.control_change(0, 121, 0);
        assert_eq!(engine.channel_state(0).depth, 0.0);
        out
    }
    let power = |x: &[f32]| x.iter().map(|x| x * x).sum::<f32>();
    let front = render(0, 0.0);
    let back = render(127, 0.0);
    assert!(power(&front) > 1.0 && power(&back) <= 0.26 * power(&front));
    let wet_front = render(0, 0.55);
    let wet_back = render(127, 0.55);
    let delta = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(x, y)| x - y).collect::<Vec<_>>();
    let field = delta(&wet_front, &front);
    assert!(power(&field) > 0.01);
    let residual = delta(&field, &delta(&wet_back, &back));
    assert!(power(&residual) / power(&field) < 1e-6);
    assert!(parse_session("session 1\ntrack x 0 0:5 depth=128").is_err());
}

#[test]
fn orchestral_example_uses_the_stage_and_complete_coda() {
    let s = parse_session(include_str!("../../../web/scores/tide_of_stars.shp")).unwrap();
    assert_eq!(s.tracks.len(), 13);
    assert!((98.0..99.0).contains(&s.song.duration_secs));
    assert!(s.song.events.iter().any(|e| matches!(
        e.event,
        MidiEvent::ControlChange {
            cc: 16,
            value: 1..=127,
            ..
        }
    )));
}
