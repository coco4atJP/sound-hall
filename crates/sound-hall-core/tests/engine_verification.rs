use std::f32::consts::TAU;

use sound_hall_core::{
    all_drums, all_presets, get_preset, list_demos, parse_demo, parse_score, parse_smf,
    write_wav_i16, MasterDynamics, MidiSequencer, SoundHallEngine,
};

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0_f32, |m, &s| m.max(s.abs()))
}

/// Estimates fundamental frequency using DFT search near expected Hz + harmonic product check.
fn measure_fundamental_hz(mono: &[f32], sr: f32, expected_hz: f32) -> f32 {
    // Analyze steady-state window after initial attack transient
    let start = ((0.12 * sr) as usize).min(mono.len() / 3);
    let len = ((0.22 * sr) as usize).min(mono.len() - start);
    let slice = &mono[start..start + len];
    let n = slice.len() as f32;

    // Fine frequency grid spanning [expected * 0.45, expected * 2.2] to catch octave errors too!
    let f_min = (expected_hz * 0.45).max(30.0);
    let f_max = (expected_hz * 2.2).min(0.42 * sr);
    let steps = 400;
    let mut best_f = expected_hz;
    let mut best_mag = -1.0_f32;

    for i in 0..=steps {
        let f = f_min + (f_max - f_min) * (i as f32 / steps as f32);
        let w = TAU * f / sr;
        let mut re = 0.0_f32;
        let mut im = 0.0_f32;
        for (k, &x) in slice.iter().enumerate() {
            // Hann window reduces spectral leakage
            let win = 0.5 * (1.0 - (TAU * k as f32 / n).cos());
            let angle = w * k as f32;
            re += x * win * angle.cos();
            im -= x * win * angle.sin();
        }
        let mag = re * re + im * im;
        // Slight preference for fundamental over exact 2x octave if fundamental is strong
        if mag > best_mag {
            best_mag = mag;
            best_f = f;
        }
    }

    // Real instruments (oboe, bassoon, low brass) often radiate a fundamental weaker than
    // their 2nd/3rd partial. If the strongest peak is such a partial of the expected pitch,
    // accept the expected fundamental only when it is genuinely present (> -16 dB) — a true
    // octave error (missing fundamental) still fails.
    let mag_at = |f: f32| {
        let w = TAU * f / sr;
        let (mut re, mut im) = (0.0_f32, 0.0_f32);
        for (k, &x) in slice.iter().enumerate() {
            let win = 0.5 * (1.0 - (TAU * k as f32 / n).cos());
            re += x * win * (w * k as f32).cos();
            im -= x * win * (w * k as f32).sin();
        }
        re * re + im * im
    };
    for k in [2.0_f32, 3.0] {
        let cand = best_f / k;
        if ((cand - expected_hz) / expected_hz).abs() < 0.03 && mag_at(cand) > best_mag * 0.025 {
            return cand;
        }
    }
    best_f
}

#[test]
fn verify_all_128_gm_presets_audio() {
    let sr = 44100.0_f32;
    let hold_frames = (0.40 * sr) as usize;
    let rel_frames = (0.60 * sr) as usize;
    let mut buf = vec![0.0_f32; (hold_frames + rel_frames) * 2];

    for preset in all_presets().iter() {
        let mut engine = SoundHallEngine::new(sr);
        engine.program_change(0, preset.program);

        // Choose representative pitch inside instrument's comfortable range
        let pitch = if (preset.pitch_range.0..=preset.pitch_range.1).contains(&60) {
            60
        } else {
            ((preset.pitch_range.0 as u16 + preset.pitch_range.1 as u16) / 2) as u8
        };

        engine.note_on(0, pitch, 100);
        engine.render_stereo(&mut buf[..hold_frames * 2]);
        engine.note_off(0, pitch);
        engine.render_stereo(&mut buf[hold_frames * 2..]);

        for (idx, &s) in buf.iter().enumerate() {
            assert!(
                s.is_finite(),
                "GM #{} {} produced non-finite sample at {idx}",
                preset.program,
                preset.name_en
            );
        }

        let max_p = peak(&buf);
        assert!(
            max_p <= 1.0001,
            "GM #{} {} clipped above 1.0: peak={max_p}",
            preset.program,
            preset.name_en
        );

        let hold_rms = rms(&buf[..hold_frames * 2]);
        assert!(
            hold_rms > 0.002,
            "GM #{} {} too quiet during hold: rms={hold_rms}",
            preset.program,
            preset.name_en
        );

        // Verify note stops cleanly after all_sound_off
        engine.all_sound_off();
        let mut silence = vec![0.0_f32; 512];
        engine.render_stereo(&mut silence);
        assert!(
            peak(&silence) < 1e-6,
            "GM #{} {} did not silence on all_sound_off",
            preset.program,
            preset.name_en
        );
    }
}

#[test]
fn verify_all_47_gm_drums_and_choke_groups() {
    let sr = 44100.0_f32;
    let frames = (0.5 * sr) as usize;
    let mut buf = vec![0.0_f32; frames * 2];

    for drum in all_drums().iter() {
        let mut engine = SoundHallEngine::new(sr);
        engine.note_on(9, drum.note, 110);
        engine.render_stereo(&mut buf);

        for &s in &buf {
            assert!(
                s.is_finite(),
                "Drum {} ({}) NaN/Inf",
                drum.note,
                drum.name_en
            );
        }
        let max_p = peak(&buf);
        assert!(
            max_p > 0.02 && max_p <= 1.0001,
            "Drum {} ({}) peak out of range: {max_p}",
            drum.note,
            drum.name_en
        );
    }

    // Verify Hi-Hat choke group: Closed Hi-Hat (42) chokes ringing Open Hi-Hat (46)
    let mut engine = SoundHallEngine::new(sr);
    engine.set_reverb_mix(0.0);
    engine.note_on(9, 46, 115); // Open Hi-Hat
    let mut open_pre = vec![0.0_f32; 4096 * 2];
    engine.render_stereo(&mut open_pre);
    assert!(rms(&open_pre) > 0.01);

    engine.note_on(9, 42, 115); // Closed Hi-Hat chokes 46
    let mut after_choke = vec![0.0_f32; (0.25 * sr) as usize * 2];
    engine.render_stereo(&mut after_choke);
    let tail_rms = rms(&after_choke[after_choke.len() - 4096..]);
    assert!(
        tail_rms < 0.002,
        "Open Hi-Hat should be choked quickly by Closed Hi-Hat, tail_rms={tail_rms}"
    );
}

#[test]
fn verify_pitch_accuracy_across_all_synthesis_engines() {
    let sr = 44100.0_f32;
    // Representative presets covering all 8 tonal synthesis engines + Wind subtypes
    let test_programs: &[(u8, &str)] = &[
        (0, "Acoustic Grand Piano (HammeredString)"),
        (24, "Acoustic Guitar Nylon (PluckedString)"),
        (40, "Violin (BowedString)"),
        (73, "Flute (WindBore FluteJet)"),
        (71, "Clarinet (WindBore SingleReed cylindrical)"),
        (68, "Oboe (WindBore DoubleReed)"),
        (56, "Trumpet (WindBore LipReed)"),
        (12, "Marimba (ModalPercussion)"),
        (4, "Electric Piano 1 (ModalPercussion)"),
        (5, "Electric Piano 2 (Fm4Op)"),
        (16, "Drawbar Organ (AdditiveOrgan)"),
        (81, "Lead 2 Sawtooth (FormantSubtractive)"),
    ];

    for &(note, expected_hz) in &[(69u8, 440.0_f32), (60u8, 261.6256_f32)] {
        for &(prog, label) in test_programs {
            // Skip Violin / Flute / Clarinet / Oboe / Marimba / Trumpet? Actually all support 60 & 69!
            let mut engine = SoundHallEngine::new(sr);
            engine.set_reverb_mix(0.0);
            engine.set_chorus_mix(0.0);
            engine.program_change(0, prog);
            engine.note_on(0, note, 100);

            let frames = (0.45 * sr) as usize;
            let mut stereo = vec![0.0_f32; frames * 2];
            engine.render_stereo(&mut stereo);
            let mono: Vec<f32> = stereo
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| 0.5 * (f[0] + f[1]))
                .collect();

            let measured = measure_fundamental_hz(&mono, sr, expected_hz);
            let rel_err = ((measured - expected_hz) / expected_hz).abs();
            assert!(
                rel_err < 0.03,
                "{label} (GM #{prog}) at MIDI {note} ({expected_hz:.2} Hz): measured {measured:.2} Hz (err {:.2}%)",
                rel_err * 100.0
            );
        }
    }
}

#[test]
fn verify_midi_controllers_sustain_pan_volume_pitchbend() {
    let sr = 44100.0_f32;

    // 1. Sustain Pedal (CC 64)
    let mut engine = SoundHallEngine::new(sr);
    engine.set_reverb_mix(0.0);
    engine.program_change(0, 16); // Organ sustains indefinitely while held
    engine.control_change(0, 64, 127); // Sustain ON
    engine.note_on(0, 60, 100);
    let mut buf = vec![0.0_f32; 4096 * 2];
    engine.render_stereo(&mut buf);
    engine.note_off(0, 60);
    engine.render_stereo(&mut buf);
    assert!(rms(&buf) > 0.05, "Sustain pedal should keep voice sounding");
    engine.control_change(0, 64, 0); // Sustain OFF
    let mut tail = vec![0.0_f32; 8192 * 2];
    engine.render_stereo(&mut tail);
    assert!(
        rms(&tail[tail.len() - 2048..]) < 0.005,
        "Releasing sustain pedal should release held voice"
    );

    // 2. Pan (CC 10)
    let mut pan_eng = SoundHallEngine::new(sr);
    pan_eng.set_reverb_mix(0.0);
    pan_eng.set_chorus_mix(0.0);
    pan_eng.program_change(0, 80);
    pan_eng.control_change(0, 10, 0); // Hard Left
    pan_eng.note_on(0, 60, 100);
    let mut pan_buf = vec![0.0_f32; 4096 * 2];
    pan_eng.render_stereo(&mut pan_buf);
    let left_l: Vec<f32> = pan_buf.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    let left_r: Vec<f32> = pan_buf.as_chunks::<2>().0.iter().map(|f| f[1]).collect();
    assert!(
        rms(&left_l) > rms(&left_r) * 10.0,
        "Pan 0 should isolate left"
    );

    // 3. Volume (CC 7)
    let mut vol_eng = SoundHallEngine::new(sr);
    vol_eng.set_reverb_mix(0.0);
    vol_eng.program_change(0, 16);
    vol_eng.control_change(0, 7, 10);
    vol_eng.note_on(0, 60, 100);
    let mut quiet = vec![0.0_f32; 4096 * 2];
    vol_eng.render_stereo(&mut quiet);
    assert!(rms(&quiet) < 0.05);

    // 4. Pitch Bend (14-bit)
    let mut bend_eng = SoundHallEngine::new(sr);
    bend_eng.set_reverb_mix(0.0);
    bend_eng.set_chorus_mix(0.0);
    bend_eng.program_change(0, 81);
    bend_eng.pitch_bend(0, 16383); // +2 semitones above A4 -> ~493.88 Hz (B4)
    bend_eng.note_on(0, 69, 100);
    let mut bend_buf = vec![0.0_f32; (0.4 * sr) as usize * 2];
    bend_eng.render_stereo(&mut bend_buf);
    let mono: Vec<f32> = bend_buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| 0.5 * (f[0] + f[1]))
        .collect();
    let measured = measure_fundamental_hz(&mono, sr, 493.88);
    assert!(
        (measured - 493.88).abs() < 12.0,
        "Pitch bend +2st measured={measured}"
    );
}

#[test]
fn verify_smf_type1_parser_and_wav_export() {
    // Build valid Format 1 MIDI in-memory:
    // Track 0: tempo 120 BPM (500_000 us/qn)
    // Track 1: Program 0 (Grand Piano), C4+E4+G4 NoteOn at 0, NoteOff at 480 ticks
    // Track 2: Channel 9 kick (36) + hihat (42) at 0 and 240 ticks
    let mut mid = Vec::new();
    mid.extend_from_slice(b"MThd");
    mid.extend_from_slice(&6u32.to_be_bytes());
    mid.extend_from_slice(&1u16.to_be_bytes()); // format 1
    mid.extend_from_slice(&3u16.to_be_bytes()); // 3 tracks
    mid.extend_from_slice(&480u16.to_be_bytes()); // 480 tpqn

    // Track 0 (tempo + EOT)
    let t0 = [
        0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20, // 500_000 us = 120 BPM
        0x00, 0xFF, 0x2F, 0x00,
    ];
    mid.extend_from_slice(b"MTrk");
    mid.extend_from_slice(&(t0.len() as u32).to_be_bytes());
    mid.extend_from_slice(&t0);

    // Track 1 (Piano chord)
    let t1 = [
        0x00, 0xC0, 0x00, // Program Change ch0 -> 0
        0x00, 0x90, 60, 100, // C4 on
        0x00, 0x90, 64, 96, // E4 on
        0x00, 0x90, 67, 96, // G4 on
        0x83, 0x60, 0x80, 60, 0, // delta 480 -> C4 off
        0x00, 0x80, 64, 0, 0x00, 0x80, 67, 0, 0x00, 0xFF, 0x2F, 0x00,
    ];
    mid.extend_from_slice(b"MTrk");
    mid.extend_from_slice(&(t1.len() as u32).to_be_bytes());
    mid.extend_from_slice(&t1);

    // Track 2 (Drums ch9)
    let t2 = [
        0x00, 0x99, 36, 110, // Kick on
        0x00, 0x99, 42, 95, // HiHat on
        0x81, 0x70, 0x99, 42, 90, // delta 240 -> HiHat on
        0x00, 0xFF, 0x2F, 0x00,
    ];
    mid.extend_from_slice(b"MTrk");
    mid.extend_from_slice(&(t2.len() as u32).to_be_bytes());
    mid.extend_from_slice(&t2);

    let song = parse_smf(&mid).expect("SMF should parse cleanly");
    assert_eq!(song.track_names.len(), 3);
    assert!(song.duration_secs >= 0.45 && song.duration_secs <= 0.60);

    let mut engine = SoundHallEngine::new(44100.0);
    let audio = MidiSequencer::render_to_buffer(&song, &mut engine, 0.5);
    assert!(rms(&audio) > 0.01);

    let mut wav_bytes = Vec::new();
    write_wav_i16(&mut wav_bytes, 44100, 2, &audio, true).unwrap();
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
}

#[test]
fn verify_all_built_in_demos_and_example_scores() {
    for demo in list_demos() {
        let song = sound_hall_core::parse_score(demo.score)
            .unwrap_or_else(|e| panic!("demo '{}' failed to parse: {e}", demo.id));
        assert!(parse_demo(demo.id).is_some());
        assert!(
            song.duration_secs > 1.0 && !song.events.is_empty(),
            "demo {} empty",
            demo.id
        );
        let mut engine = SoundHallEngine::new(22050.0);
        let samples = MidiSequencer::render_to_buffer(&song, &mut engine, 0.4);
        assert!(samples.iter().all(|s| s.is_finite()));
        assert!(rms(&samples) > 0.01, "demo {} silent", demo.id);
    }

    for path in [
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/orchestral_showcase.shs"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/japanese_ensemble.shs"
        ),
    ] {
        let content = std::fs::read_to_string(path).expect("example score readable");
        let song = parse_score(&content).expect("example score parses");
        let mut engine = SoundHallEngine::new(22050.0);
        let samples = MidiSequencer::render_to_buffer(&song, &mut engine, 0.4);
        assert!(samples.iter().all(|s| s.is_finite()));
        assert!(rms(&samples) > 0.01);
    }
}

#[test]
fn verify_voice_stealing_remains_bounded_and_clean() {
    let sr = 44100.0;
    let mut engine = SoundHallEngine::with_polyphony(sr, 8);
    engine.program_change(0, 0);
    for note in 48..72 {
        engine.note_on(0, note, 100);
    }
    let mut buf = vec![0.0_f32; 4096 * 2];
    engine.render_stereo(&mut buf);
    assert!(buf.iter().all(|s| s.is_finite()));
    assert!(peak(&buf) <= 1.0001);
    assert!(engine.active_voice_count() <= 16);
}

#[test]
fn verify_preset_lookup_and_search() {
    assert_eq!(get_preset(77).name_en, "Shakuhachi");
    assert_eq!(sound_hall_core::find_preset("尺八").unwrap().program, 77);
    assert_eq!(sound_hall_core::find_preset("koto").unwrap().program, 107);
    assert_eq!(sound_hall_core::find_preset("0").unwrap().program, 0);
}

#[test]
fn audit_smf_malformed_and_overflow_inputs() {
    use sound_hall_core::{MidiSong, SmfError, TimedEvent};

    // Truncated header
    assert!(parse_smf(b"MThd\x00").is_err());

    // Declared track_len = u32::MAX (must fail with UnexpectedEof without overflow)
    let mut giant_trk = Vec::new();
    giant_trk.extend_from_slice(b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x01\xe0");
    giant_trk.extend_from_slice(b"MTrk\xff\xff\xff\xff\x00\xff\x2f\x00");
    assert_eq!(parse_smf(&giant_trk).unwrap_err(), SmfError::UnexpectedEof);

    // SMPTE division 0x8001 (-128 fps in i8 -> must not panic on negation)
    let smpte_min = [
        b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0x80, 0x01, b'M', b'T', b'r', b'k', 0, 0,
        0, 4, 0x00, 0xFF, 0x2F, 0x00,
    ];
    assert_eq!(
        parse_smf(&smpte_min).unwrap_err(),
        SmfError::UnsupportedDivision
    );

    // Non-MTrk unknown chunk skipped before valid MTrk
    let mut with_unknown = Vec::new();
    with_unknown.extend_from_slice(b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x01\xe0");
    with_unknown.extend_from_slice(b"JUNK\x00\x00\x00\x02\xaa\xbb");
    let trk_body = [
        0x00, 0x90, 60, 100, 0x40, 0x80, 60, 0, 0x00, 0xFF, 0x2F, 0x00,
    ];
    with_unknown.extend_from_slice(b"MTrk");
    with_unknown.extend_from_slice(&(trk_body.len() as u32).to_be_bytes());
    with_unknown.extend_from_slice(&trk_body);
    let parsed = parse_smf(&with_unknown).expect("unknown chunk should be skipped");
    assert_eq!(parsed.track_names.len(), 1);
    assert!(!parsed.events.is_empty());

    // Giant duration song capped without OOM
    let huge_song = MidiSong::new(
        vec![
            TimedEvent {
                time_sec: 0.0,
                event: sound_hall_core::MidiEvent::NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 100,
                },
            },
            TimedEvent {
                time_sec: 1.0e9,
                event: sound_hall_core::MidiEvent::NoteOff {
                    channel: 0,
                    note: 60,
                },
            },
        ],
        vec!["Giant".to_string()],
    );
    let mut engine = SoundHallEngine::new(22050.0);
    let buf = MidiSequencer::render_to_buffer_with_max_secs(&huge_song, &mut engine, 0.2, 0.25);
    assert!(buf.len() <= (22050 * 2));
    assert!(buf.iter().all(|s| s.is_finite()));
}

#[test]
fn audit_score_repeat_bomb_and_nan_inputs() {
    assert!(parse_score("((((((c4)*64)*64)*64)*64)*64)*64").is_err());
    assert!(parse_score(&format!("{}c4{}", "(".repeat(20), ")".repeat(20))).is_err());
    assert!(parse_score("tempo NaN\nc4\n").is_err());
    assert!(parse_score("tempo inf\nc4\n").is_err());
    assert!(parse_score("cNaN\n").is_err());
}

#[test]
fn audit_engine_nan_parameters_and_cc121_sustain_release() {
    let mut engine = SoundHallEngine::new(f32::NAN);
    engine.set_master_gain(f32::NAN);
    engine.set_reverb_mix(f32::NAN);
    engine.set_chorus_mix(f32::NAN);
    engine.program_change(0, 16);
    engine.control_change(0, 64, 127);
    engine.note_on(0, 60, 100);
    let mut buf = vec![0.0_f32; 2048 * 2];
    engine.render_stereo(&mut buf);
    assert!(buf.iter().all(|s| s.is_finite()));
    assert!(rms(&buf) > 0.01);

    // NoteOff held by sustain, then CC 121 (Reset All Controllers) releases sustained voices
    engine.note_off(0, 60);
    engine.control_change(0, 121, 0);
    let mut tail = vec![0.0_f32; 8192 * 2];
    engine.render_stereo(&mut tail);
    assert!(rms(&tail[tail.len() - 2048..]) < 0.005);
}

#[test]
fn audit_wav_validation_rejects_invalid_params() {
    use sound_hall_core::write_wav_f32;
    use std::io::ErrorKind;

    let mut out = Vec::new();
    let err = write_wav_i16(&mut out, 0, 2, &[], false).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = write_wav_i16(&mut out, 44100, 0, &[], false).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = write_wav_f32(&mut out, 0, 2, &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = write_wav_f32(&mut out, 44100, 0, &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
}

/// Renders one dry note (no reverb/chorus) and returns interleaved stereo samples.
fn render_dry_note(program: u8, note: u8, velocity: u8, secs: f32) -> Vec<f32> {
    let sr = 44100.0_f32;
    let mut engine = SoundHallEngine::new(sr);
    engine.set_reverb_mix(0.0);
    engine.set_chorus_mix(0.0);
    engine.program_change(0, program);
    engine.note_on(0, note, velocity);
    let mut buf = vec![0.0_f32; (secs * sr) as usize * 2];
    engine.render_stereo(&mut buf);
    buf
}

/// Loudest 100 ms RMS window (dB) — a short-term loudness proxy fair to both
/// percussive and sustained sounds.
fn short_term_db(samples: &[f32]) -> f32 {
    let win = 4410 * 2;
    let hop = win / 4;
    let mut best = 0.0_f32;
    let mut i = 0;
    while i + win <= samples.len() {
        best = best.max(rms(&samples[i..i + win]));
        i += hop;
    }
    20.0 * best.max(1e-9).log10()
}

fn representative_pitch(program: u8) -> u8 {
    let (lo, hi) = get_preset(program).pitch_range;
    if (lo..=hi).contains(&60) {
        60
    } else {
        ((lo as u16 + hi as u16) / 2) as u8
    }
}

#[test]
fn verify_preset_loudness_is_balanced() {
    // Sanity guardrail only: natural per-instrument level differences are intended (this
    // test does not ask presets to be calibrated to a target loudness), so it just catches
    // grossly broken/outlier presets far from the median.
    let levels: Vec<(u8, f32)> = (0..128u8)
        .map(|p| {
            let buf = render_dry_note(p, representative_pitch(p), 100, 0.6);
            (p, short_term_db(&buf))
        })
        .collect();
    let mut sorted: Vec<f32> = levels.iter().map(|&(_, l)| l).collect();
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let quietest = levels
        .iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .copied()
        .unwrap();
    let loudest = levels
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .copied()
        .unwrap();
    eprintln!(
        "preset loudness spread from median {median:.2} dBFS: {:+.2} dB (GM #{} {}) .. {:+.2} dB (GM #{} {})",
        quietest.1 - median,
        quietest.0,
        get_preset(quietest.0).name_en,
        loudest.1 - median,
        loudest.0,
        get_preset(loudest.0).name_en,
    );
    for (p, l) in levels {
        assert!(
            (l - median).abs() < 8.0,
            "GM #{p} {} is {:+.1} dB from the preset median (broken preset?)",
            get_preset(p).name_en,
            l - median
        );
    }
}

#[test]
fn verify_strings_are_dc_free_and_sustain() {
    // Piano, nylon guitar, finger bass, harp, koto
    for &program in &[0u8, 24, 33, 46, 107] {
        let note = representative_pitch(program);
        let buf = render_dry_note(program, note, 100, 2.0);
        let mono: Vec<f32> = buf.chunks(2).map(|f| 0.5 * (f[0] + f[1])).collect();
        let first = &mono[..44100];
        let mean = first.iter().sum::<f32>() / first.len() as f32;
        assert!(
            mean.abs() < 0.02 * rms(first),
            "GM #{program} has a DC offset: mean={mean} rms={}",
            rms(first)
        );
        // A held plucked/struck string must still ring after one second
        let early = rms(&mono[2205..6615]);
        let late = rms(&mono[44100..48510]);
        assert!(
            late > early * 0.03,
            "GM #{program} decays too fast: early={early} late={late}"
        );
    }
}

#[test]
fn verify_velocity_shapes_loudness_and_timbre() {
    // Piano, nylon guitar, vibraphone, strings, trumpet, flute, saw lead, organ
    for &program in &[0u8, 24, 11, 48, 56, 73, 81, 16] {
        let note = representative_pitch(program);
        let soft = short_term_db(&render_dry_note(program, note, 30, 0.6));
        let loud = short_term_db(&render_dry_note(program, note, 127, 0.6));
        assert!(
            loud - soft > 7.5,
            "GM #{program} velocity range too flat: {:.1} dB",
            loud - soft
        );
    }

    // Harder piano strikes must be brighter: ratio of high-passed (first-difference)
    // energy to total energy rises with velocity.
    let brightness = |vel: u8| {
        let buf = render_dry_note(0, 60, vel, 0.3);
        let mono: Vec<f32> = buf.chunks(2).map(|f| 0.5 * (f[0] + f[1])).collect();
        let diff: Vec<f32> = mono.windows(2).map(|w| w[1] - w[0]).collect();
        rms(&diff) / rms(&mono).max(1e-9)
    };
    let (pp, ff) = (brightness(30), brightness(127));
    assert!(
        ff > pp * 1.3,
        "piano timbre should brighten with velocity: pp={pp} ff={ff}"
    );
}

#[test]
fn verify_master_limiter_keeps_dense_mix_clean() {
    let sr = 44100.0_f32;
    let mut engine = SoundHallEngine::new(sr);
    engine.set_master_gain(2.5);
    for ch in 0..8u8 {
        engine.program_change(ch, [0u8, 48, 61, 81, 89, 19, 33, 56][ch as usize]);
        for n in [48u8, 55, 60, 64, 67] {
            engine.note_on(ch, n, 127);
        }
    }
    let mut buf = vec![0.0_f32; (1.0 * sr) as usize * 2];
    engine.render_stereo(&mut buf);
    assert!(buf.iter().all(|s| s.is_finite()));
    assert!(
        peak(&buf) <= 0.95,
        "limiter ceiling exceeded: {}",
        peak(&buf)
    );
    assert!(engine.limiter_gain() < 1.0, "limiter should be engaged");
    let mean_l = buf.iter().step_by(2).sum::<f32>() / (buf.len() / 2) as f32;
    assert!(mean_l.abs() < 0.01, "master output carries DC: {mean_l}");
}

/// Dense 8-channel, 40-note chord used for master-dynamics A/B tests. `warm_secs` is
/// rendered and discarded first so the Gentle compressor's 10 ms attack has settled.
fn render_dense_master(
    mode: MasterDynamics,
    master_gain: f32,
    warm_secs: f32,
    secs: f32,
) -> (SoundHallEngine, Vec<f32>) {
    let sr = 44100.0_f32;
    let mut engine = SoundHallEngine::new(sr);
    engine.set_master_dynamics(mode);
    engine.set_master_gain(master_gain);
    for ch in 0..8u8 {
        engine.program_change(ch, [0u8, 48, 61, 81, 89, 19, 33, 56][ch as usize]);
        for n in [48u8, 55, 60, 64, 67] {
            engine.note_on(ch, n, 127);
        }
    }
    if warm_secs > 0.0 {
        let mut warm = vec![0.0_f32; (warm_secs * sr) as usize * 2];
        engine.render_stereo(&mut warm);
    }
    let mut buf = vec![0.0_f32; (secs * sr) as usize * 2];
    engine.render_stereo(&mut buf);
    (engine, buf)
}

#[test]
fn master_dynamics_defaults_preserve_legacy_and_modes_apply_values() {
    let legacy_headroom_db = 20.0 * 0.45_f32.log10();
    let legacy_ceiling_db = 20.0 * 0.944_f32.log10();

    let mut engine = SoundHallEngine::new(44100.0);
    assert_eq!(engine.master_dynamics(), MasterDynamics::LimiterOnly);
    assert!((engine.bus_headroom_db() - legacy_headroom_db).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() - legacy_ceiling_db).abs() < 1e-4);

    // Default mode and an explicit LimiterOnly selection render identically.
    let render = |mode: Option<MasterDynamics>| {
        let mut engine = SoundHallEngine::new(44100.0);
        if let Some(mode) = mode {
            engine.set_master_dynamics(mode);
        }
        engine.set_reverb_mix(0.0);
        engine.program_change(0, 0);
        engine.note_on(0, 60, 100);
        let mut buf = vec![0.0_f32; 2048 * 2];
        engine.render_stereo(&mut buf);
        buf
    };
    assert_eq!(render(None), render(Some(MasterDynamics::LimiterOnly)));

    // Each mode applies its documented headroom and ceiling.
    engine.set_master_dynamics(MasterDynamics::Transparent);
    assert!((engine.bus_headroom_db() + 12.0).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() + 1.0).abs() < 1e-4);

    engine.set_master_dynamics(MasterDynamics::Gentle);
    assert!((engine.bus_headroom_db() - legacy_headroom_db).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() - legacy_ceiling_db).abs() < 1e-4);

    engine.set_master_dynamics(MasterDynamics::LimiterOnly);
    assert!((engine.bus_headroom_db() - legacy_headroom_db).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() - legacy_ceiling_db).abs() < 1e-4);

    // Manual setters override the mode's values but keep the mode itself; choosing a
    // mode again restores its preset values.
    engine.set_master_dynamics(MasterDynamics::Gentle);
    engine.set_bus_headroom_db(-9.5);
    engine.set_limiter_ceiling_db(-2.5);
    assert_eq!(engine.master_dynamics(), MasterDynamics::Gentle);
    assert!((engine.bus_headroom_db() + 9.5).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() + 2.5).abs() < 1e-4);
    engine.set_master_dynamics(MasterDynamics::Transparent);
    assert!((engine.bus_headroom_db() + 12.0).abs() < 1e-4);
    assert!((engine.limiter_ceiling_db() + 1.0).abs() < 1e-4);
}

#[test]
fn master_headroom_and_ceiling_setters_clamp_and_handle_nan() {
    let mut engine = SoundHallEngine::new(44100.0);
    let legacy_headroom_db = 20.0 * 0.45_f32.log10();
    let legacy_ceiling_db = 20.0 * 0.944_f32.log10();

    engine.set_bus_headroom_db(-100.0);
    assert!((engine.bus_headroom_db() + 24.0).abs() < 1e-4);
    engine.set_bus_headroom_db(12.0);
    assert!(engine.bus_headroom_db().abs() < 1e-4);
    engine.set_bus_headroom_db(f32::NAN);
    assert!((engine.bus_headroom_db() - legacy_headroom_db).abs() < 1e-4);
    engine.set_bus_headroom_db(f32::INFINITY);
    assert!((engine.bus_headroom_db() - legacy_headroom_db).abs() < 1e-4);

    engine.set_limiter_ceiling_db(-100.0);
    assert!((engine.limiter_ceiling_db() + 12.0).abs() < 1e-4);
    engine.set_limiter_ceiling_db(5.0);
    assert!(engine.limiter_ceiling_db().abs() < 1e-4);
    engine.set_limiter_ceiling_db(f32::NAN);
    assert!((engine.limiter_ceiling_db() - legacy_ceiling_db).abs() < 1e-4);
    engine.set_limiter_ceiling_db(f32::NEG_INFINITY);
    assert!((engine.limiter_ceiling_db() - legacy_ceiling_db).abs() < 1e-4);

    // Extreme allowed limits still render finite audio below the new ceiling.
    engine.set_limiter_ceiling_db(-12.0);
    engine.set_bus_headroom_db(0.0);
    engine.program_change(0, 0);
    engine.note_on(0, 60, 120);
    let mut buf = vec![0.0_f32; 4096 * 2];
    engine.render_stereo(&mut buf);
    assert!(buf.iter().all(|s| s.is_finite()));
    assert!(peak(&buf) <= 10.0_f32.powf(-12.0 / 20.0) + 1e-3);
}

#[test]
fn limiter_stats_track_activity_survive_rendering_and_reset() {
    let mut engine = SoundHallEngine::new(44100.0);
    assert_eq!(engine.limiter_min_gain(), 1.0);
    assert_eq!(engine.limiter_active_fraction(), 0.0);

    // Silence before any limiting leaves the stats at their transparent values.
    let mut silence = vec![0.0_f32; 512 * 2];
    engine.render_stereo(&mut silence);
    assert_eq!(engine.limiter_min_gain(), 1.0);
    assert_eq!(engine.limiter_active_fraction(), 0.0);

    let (mut engine, _loud) = render_dense_master(MasterDynamics::LimiterOnly, 2.5, 0.0, 0.25);
    let min_gain = engine.limiter_min_gain();
    let active = engine.limiter_active_fraction();
    assert!(min_gain < 1.0, "limiter min gain={min_gain}");
    assert!(active > 0.0, "limiter active fraction={active}");

    // all_sound_off resets audio state but preserves metering history.
    let before_min = engine.limiter_min_gain();
    let before_active = engine.limiter_active_fraction();
    engine.all_sound_off();
    assert_eq!(engine.limiter_min_gain(), before_min);
    assert_eq!(engine.limiter_active_fraction(), before_active);

    // Normal rendering keeps accumulating stats rather than wiping them: silence after
    // all_sound_off dilutes the active fraction while retaining the observed minimum.
    let mut tail = vec![0.0_f32; (0.05 * 44100.0) as usize * 2];
    engine.render_stereo(&mut tail);
    assert!((engine.limiter_min_gain() - min_gain).abs() < 1e-7);
    assert!(engine.limiter_active_fraction() > 0.0);
    assert!(engine.limiter_active_fraction() < active);

    // reset() (full engine reset) clears the stats.
    engine.reset();
    assert_eq!(engine.limiter_min_gain(), 1.0);
    assert_eq!(engine.limiter_active_fraction(), 0.0);

    // reset_limiter_stats clears metering without touching active voices.
    let (mut engine, _loud) = render_dense_master(MasterDynamics::LimiterOnly, 2.5, 0.0, 0.2);
    let voices = engine.active_voice_count();
    assert!(engine.limiter_min_gain() < 1.0 && engine.limiter_active_fraction() > 0.0);
    engine.reset_limiter_stats();
    assert_eq!(engine.limiter_min_gain(), 1.0);
    assert_eq!(engine.limiter_active_fraction(), 0.0);
    assert_eq!(engine.active_voice_count(), voices);
}

#[test]
fn transparent_engages_limiter_less_than_limiter_only_on_dense_mix() {
    // Calibrate the same chord from an un-limited reference; patch voicing changes
    // should not move this test's input outside the two modes' threshold window.
    let probe_gain = 0.01;
    let secs = 0.4;
    let (probe_engine, probe_buf) =
        render_dense_master(MasterDynamics::LimiterOnly, probe_gain, 0.0, secs);
    assert_eq!(probe_engine.limiter_active_fraction(), 0.0);
    let probe_peak = peak(&probe_buf);
    assert!(probe_peak.is_finite() && probe_peak > 0.0);
    // Effective input peak: 1.4 in LimiterOnly and about 0.78 in Transparent
    // (headroom scaling 10^(-12/20) / 0.45), under the latter's 0.89 ceiling.
    let master_gain = probe_gain * 1.4 / probe_peak;
    let (limiter_engine, limiter_buf) =
        render_dense_master(MasterDynamics::LimiterOnly, master_gain, 0.0, secs);
    let (transparent_engine, transparent_buf) =
        render_dense_master(MasterDynamics::Transparent, master_gain, 0.0, secs);

    let limiter_active = limiter_engine.limiter_active_fraction();
    let transparent_active = transparent_engine.limiter_active_fraction();
    assert!(
        limiter_active > 0.5,
        "LimiterOnly should be limiting the dense mix: {limiter_active}"
    );
    assert!(
        transparent_active < limiter_active * 0.5,
        "Transparent should engage the limiter less: {transparent_active} vs {limiter_active}"
    );
    assert!(
        transparent_engine.limiter_min_gain() > limiter_engine.limiter_min_gain(),
        "Transparent should reduce less: {} vs {}",
        transparent_engine.limiter_min_gain(),
        limiter_engine.limiter_min_gain()
    );
    assert!(peak(&transparent_buf) <= 0.944);
    assert!(peak(&transparent_buf) < peak(&limiter_buf));
}

#[test]
fn gentle_reduces_crest_factor_vs_limiter_only_at_same_settings() {
    // At this level LimiterOnly never engages the limiter (its peak is below 0.944), while
    // the Gentle compressor still rides down the dense chord, lowering peak-to-RMS ratio.
    let (limiter_engine, limiter_buf) =
        render_dense_master(MasterDynamics::LimiterOnly, 0.12, 0.25, 0.4);
    let (_gentle_engine, gentle_buf) = render_dense_master(MasterDynamics::Gentle, 0.12, 0.25, 0.4);

    assert_eq!(limiter_engine.limiter_active_fraction(), 0.0);
    assert_eq!(limiter_engine.limiter_min_gain(), 1.0);
    let crest = |buf: &[f32]| peak(buf) / rms(buf).max(1e-12);
    let limiter_crest = crest(&limiter_buf);
    let gentle_crest = crest(&gentle_buf);
    assert!(peak(&gentle_buf) < peak(&limiter_buf));
    assert!(
        gentle_crest < limiter_crest - 0.1,
        "Gentle crest {gentle_crest:.3} dB should be below LimiterOnly {limiter_crest:.3} dB"
    );
}

/// Windowed DFT magnitude² of `mono` at `f` Hz.
fn dft_mag(mono: &[f32], sr: f32, f: f32) -> f32 {
    let n = mono.len() as f32;
    let w = TAU * f / sr;
    let (mut re, mut im) = (0.0_f32, 0.0_f32);
    for (k, &x) in mono.iter().enumerate() {
        let win = 0.5 * (1.0 - (TAU * k as f32 / n).cos());
        re += x * win * (w * k as f32).cos();
        im -= x * win * (w * k as f32).sin();
    }
    re * re + im * im
}

/// Frequency of the strongest spectral peak within `center * (1 +- span)`.
fn peak_near(mono: &[f32], sr: f32, center: f32, span: f32) -> f32 {
    let steps = 240;
    let (lo, hi) = (center * (1.0 - span), center * (1.0 + span));
    (0..=steps)
        .map(|i| lo + (hi - lo) * i as f32 / steps as f32)
        .map(|f| (f, dft_mag(mono, sr, f)))
        .fold(
            (center, -1.0),
            |best, cur| if cur.1 > best.1 { cur } else { best },
        )
        .0
}

/// Power-weighted "effective frequency" of a signal from its first-difference energy
/// (equals f for a pure sine): a cheap spectral-brightness measure.
fn effective_hz(mono: &[f32], sr: f32) -> f32 {
    let diff: Vec<f32> = mono.windows(2).map(|w| w[1] - w[0]).collect();
    let ratio = (rms(&diff) / rms(mono).max(1e-9)).min(1.99);
    (ratio * 0.5).asin() * sr / core::f32::consts::PI
}

fn mono_of(buf: &[f32]) -> Vec<f32> {
    buf.chunks(2).map(|f| 0.5 * (f[0] + f[1])).collect()
}

#[test]
fn verify_piano_strings_are_inharmonic_like_a_real_grand() {
    let sr = 44100.0_f32;
    let stretch_cents = |note: u8, partial: f32| {
        let mono = mono_of(&render_dry_note(0, note, 100, 1.6));
        let seg = &mono[(0.1 * sr) as usize..(1.5 * sr) as usize];
        let f0 = 440.0 * 2.0_f32.powf((note as f32 - 69.0) / 12.0);
        let f1 = peak_near(seg, sr, f0, 0.02);
        let fp = peak_near(seg, sr, f0 * partial, 0.03);
        1200.0 * (fp / (partial * f1)).log2()
    };
    // Stiff steel strings: upper partials run sharp, more so in the treble
    let mid = stretch_cents(60, 8.0);
    let treble = stretch_cents(84, 4.0);
    assert!(
        mid > 4.0 && mid < 40.0,
        "C4 partial 8 stretch {mid:.1} cents"
    );
    assert!(treble > mid * 0.8, "C6 partial 4 stretch {treble:.1} cents");
}

#[test]
fn verify_orchestral_spectra_are_rich_and_dynamic() {
    let sr = 44100.0_f32;
    let steady = |program: u8, note: u8, vel: u8| {
        let mono = mono_of(&render_dry_note(program, note, vel, 1.0));
        mono[(0.45 * sr) as usize..(0.95 * sr) as usize].to_vec()
    };
    let hz = |note: u8| 440.0 * 2.0_f32.powf((note as f32 - 69.0) / 12.0);

    // Bowed strings and brass radiate strong upper partials (not a near-sine)
    for &(program, note) in &[(40u8, 67u8), (56, 67), (65, 61), (68, 67)] {
        let eff = effective_hz(&steady(program, note, 100), sr);
        assert!(
            eff > 2.0 * hz(note),
            "GM #{program} too dull: effective {eff:.0} Hz vs f0 {:.0} Hz",
            hz(note)
        );
    }

    // Brass blares and strings brighten when played harder
    for &program in &[56u8, 40] {
        let soft = effective_hz(&steady(program, 67, 40), sr);
        let loud = effective_hz(&steady(program, 67, 127), sr);
        assert!(
            loud > soft * 1.08,
            "GM #{program} should brighten with dynamics: pp={soft:.0} ff={loud:.0}"
        );
    }

    // Clarinet (cylindrical bore): 3rd partial far stronger than the 2nd in the low register
    let clar = steady(71, 55, 100);
    let h2 = dft_mag(&clar, sr, 2.0 * hz(55));
    let h3 = dft_mag(&clar, sr, 3.0 * hz(55));
    assert!(
        h3 > h2 * 10.0,
        "clarinet should be odd-harmonic: h2={h2} h3={h3}"
    );
}

#[test]
fn verify_wagakki_bank_select_and_voices() {
    use sound_hall_core::{bank_presets, wagakki_presets, MidiEvent, WAGAKKI_BANK};
    let sr = 44100.0_f32;

    // Every 和楽器 voice renders cleanly, audibly and balanced against the GM median
    let gm_median = {
        let mut v: Vec<f32> = [0u8, 24, 40, 56, 73, 116]
            .iter()
            .map(|&p| short_term_db(&render_dry_note(p, representative_pitch(p), 100, 0.6)))
            .collect();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };
    for preset in wagakki_presets() {
        let (lo, hi) = preset.pitch_range;
        let note = ((lo as u16 + hi as u16) / 2) as u8;
        let mut engine = SoundHallEngine::new(sr);
        engine.set_reverb_mix(0.0);
        engine.set_chorus_mix(0.0);
        engine.select_bank_program(0, WAGAKKI_BANK, preset.program);
        engine.note_on(0, note, 100);
        let mut buf = vec![0.0_f32; (0.6 * sr) as usize * 2];
        engine.render_stereo(&mut buf);
        assert!(buf.iter().all(|s| s.is_finite()), "{} NaN", preset.name_en);
        assert!(peak(&buf) <= 1.0001, "{} clipped", preset.name_en);
        let level = short_term_db(&buf);
        assert!(
            (level - gm_median).abs() < 8.0,
            "和楽器 {} ({}) is {:+.1} dB from the GM median",
            preset.name_ja,
            preset.name_en,
            level - gm_median
        );
    }

    // Bank select really switches the voice: same program, different bank, different sound
    let render_bank = |bank: u8| {
        let mut engine = SoundHallEngine::new(sr);
        engine.set_reverb_mix(0.0);
        engine.select_bank_program(0, bank, 9);
        engine.note_on(0, 69, 100);
        let mut buf = vec![0.0_f32; 8192 * 2];
        engine.render_stereo(&mut buf);
        buf
    };
    let gm_glock = render_bank(0); // GM #9 Glockenspiel
    let hichiriki = render_bank(WAGAKKI_BANK); // 和楽器 #9 篳篥
    let diff: f32 = gm_glock
        .iter()
        .zip(&hichiriki)
        .map(|(a, b)| (a - b).abs())
        .sum();
    assert!(diff > 1.0, "bank select must change the instrument");
    assert_eq!(bank_presets(WAGAKKI_BANK)[9].name_ja, "篳篥");

    // Pitched 和楽器 are in tune (篠笛, 篳篥, 笙, 琵琶, 胡弓)
    for &(prog, note) in &[(6u8, 79u8), (9, 69), (10, 76), (0, 52), (5, 69)] {
        let mut engine = SoundHallEngine::new(sr);
        engine.set_reverb_mix(0.0);
        engine.set_chorus_mix(0.0);
        engine.select_bank_program(0, WAGAKKI_BANK, prog);
        engine.note_on(0, note, 100);
        let mut buf = vec![0.0_f32; (0.9 * sr) as usize * 2];
        engine.render_stereo(&mut buf);
        let mono = mono_of(&buf);
        let expected = 440.0 * 2.0_f32.powf((note as f32 - 69.0) / 12.0);
        let measured = measure_fundamental_hz(&mono[(0.35 * sr) as usize..], sr, expected);
        assert!(
            ((measured - expected) / expected).abs() < 0.03,
            "和楽器 #{prog} at MIDI {note}: measured {measured:.1} Hz, expected {expected:.1} Hz"
        );
    }

    // Scores select the bank by instrument name
    let song = parse_score("track Fue program=龍笛\no5 c4\n").unwrap();
    let has_bank = song.events.iter().any(|e| {
        matches!(
            e.event,
            MidiEvent::ControlChange {
                cc: 0,
                value: 1,
                ..
            }
        )
    });
    assert!(has_bank, "program=龍笛 must emit Bank Select 1");
    for id in ["matsuri", "gagaku"] {
        let song = parse_demo(id).unwrap();
        let mut engine = SoundHallEngine::new(sr);
        let audio = MidiSequencer::render_to_buffer(&song, &mut engine, 1.0);
        assert!(audio.iter().all(|s| s.is_finite()) && rms(&audio) > 0.01);
    }
}

#[test]
fn verify_piano_register_decay_dampers_and_pedal_resonance() {
    let sr = 44100.0_f32;
    let level = |buf: &[f32], from: f32, to: f32| {
        rms(&buf[(from * sr) as usize * 2..(to * sr) as usize * 2]).max(1e-12)
    };
    // Treble strings must keep ringing: C6 still within 30 dB after one second, and the
    // top of the keyboard is audible for well over half a second.
    for &(note, max_drop_db) in &[(84u8, 30.0_f32), (96, 40.0), (108, 55.0)] {
        let buf = render_dry_note(0, note, 90, 1.2);
        let drop = 20.0 * (level(&buf, 0.0, 0.05) / level(&buf, 1.0, 1.1)).log10();
        assert!(
            drop < max_drop_db,
            "piano note {note} dies too fast: {drop:.1} dB after 1 s"
        );
    }

    // Releasing a damped key stops the string; the undamped top strings ring on.
    let released_ratio = |note: u8| {
        let mut engine = SoundHallEngine::new(sr);
        engine.set_reverb_mix(0.0);
        engine.set_chorus_mix(0.0);
        engine.note_on(0, note, 90);
        let mut held = vec![0.0_f32; (0.3 * sr) as usize * 2];
        engine.render_stereo(&mut held);
        engine.note_off(0, note);
        let mut after = vec![0.0_f32; (0.6 * sr) as usize * 2];
        engine.render_stereo(&mut after);
        rms(&after[(0.5 * sr) as usize * 2..]) / rms(&held[(0.2 * sr) as usize * 2..]).max(1e-9)
    };
    assert!(released_ratio(60) < 0.01, "damper must stop middle C");
    assert!(
        released_ratio(96) > 0.05,
        "top strings have no dampers and must keep ringing after release"
    );

    // Sustain pedal: open strings resonate in sympathy and add energy to the decay.
    let tail = |pedal: bool| {
        let mut engine = SoundHallEngine::new(sr);
        engine.set_reverb_mix(0.0);
        engine.set_chorus_mix(0.0);
        if pedal {
            engine.control_change(0, 64, 127);
        }
        for n in [48u8, 60, 64, 67] {
            engine.note_on(0, n, 90);
        }
        let mut buf = vec![0.0_f32; (2.0 * sr) as usize * 2];
        engine.render_stereo(&mut buf);
        assert!(buf.iter().all(|s| s.is_finite()));
        level(&buf, 1.5, 2.0)
    };
    let gain_db = 20.0 * (tail(true) / tail(false)).log10();
    assert!(
        (0.2..6.0).contains(&gain_db),
        "pedal resonance should be audible but subtle: {gain_db:+.1} dB"
    );
}

#[test]
fn verify_piano_restrike_keeps_one_voice_per_key() {
    // A repeated key strikes the strings that are still moving; it does not stack voices.
    let sr = 44100.0_f32;
    let mut engine = SoundHallEngine::new(sr);
    engine.program_change(0, 0);
    let mut buf = vec![0.0_f32; 4410 * 2];
    for _ in 0..4 {
        engine.note_on(0, 60, 90);
        engine.render_stereo(&mut buf);
    }
    assert_eq!(
        engine.active_voice_count(),
        1,
        "restrikes must reuse the voice"
    );
    assert!(rms(&buf) > 1e-3, "the restruck note must sound");
    assert!(buf.iter().all(|s| s.is_finite()));
}

#[test]
fn verify_piano_two_stage_decay_and_unison_beating() {
    // Coupled unison strings: a fast "prompt" decay followed by a slower aftersound, with
    // a gently fluctuating envelope rather than a single exponential.
    let buf = render_dry_note(0, 57, 90, 8.0);
    let mono = mono_of(&buf);
    let win = 4410;
    let env: Vec<f32> = mono
        .chunks(win)
        .map(|c| 20.0 * rms(c).max(1e-9).log10())
        .collect();
    let slope = |a: usize, b: usize| (env[b] - env[a]) / ((b - a) as f32 * 0.1);
    let prompt = slope(1, 10); // 0.1–1.0 s
    let after = slope(40, 75); // 4.0–7.5 s
    assert!(
        prompt < after - 1.0,
        "prompt decay {prompt:.1} dB/s should be faster than aftersound {after:.1} dB/s"
    );
    assert!(
        after < -0.5,
        "aftersound must still decay ({after:.1} dB/s)"
    );
}

#[test]
fn verify_piano_decay_follows_a_real_grand_not_a_plucked_string() {
    // Measured on the Salamander Grand Piano recordings (50 ms windows, level re the loudest
    // of the first four): from the middle up the prompt sound falls about 20 dB in the first
    // second, then the aftersound keeps the note ringing for many seconds. Two seconds after
    // the strike a real grand is still only 21–35 dB down, a plucked string long gone.
    let curve = |program: u8, note: u8| {
        let buf = render_dry_note(program, note, 80, 6.0);
        let mono = mono_of(&buf);
        let win = 2205;
        let env: Vec<f32> = mono
            .chunks(win)
            .map(|c| 20.0 * rms(c).max(1e-9).log10())
            .collect();
        let top = env[..4].iter().cloned().fold(-300.0, f32::max);
        move |t: f32| env[(t / 0.05) as usize] - top
    };
    // (key, level at 2 s on the recordings minus 8 dB of tolerance)
    for &(note, floor_2s) in &[
        (36u8, -29.0_f32),
        (48, -32.0),
        (60, -34.0),
        (72, -31.0),
        (84, -43.0),
    ] {
        let at = curve(0, note)(2.0);
        assert!(
            at > floor_2s,
            "piano note {note}: {at:.1} dB at 2 s, below {floor_2s} dB"
        );
    }
    // The prompt sound really is prompt (recordings: −23 dB at C4, −22 dB at C5 after 1 s).
    for &note in &[60u8, 72] {
        let at = curve(0, note)(1.0);
        assert!(
            at < -12.0,
            "piano note {note}: only {at:.1} dB down after 1 s"
        );
    }
    // Middle C on the piano still rings when the same note on the nylon guitar is gone.
    let (p, g) = (curve(0, 60)(2.0), curve(24, 60)(2.0));
    assert!(p > g + 20.0, "piano {p:.1} dB vs guitar {g:.1} dB at 2 s");
}

#[test]
fn verify_piano_soundboard_response_is_smooth_and_finite() {
    use sound_hall_core::piano::soundboard::{radiation_target, soundboard_irs};
    let sr = 44100.0_f32;
    let irs = soundboard_irs(sr);
    let (l, r) = &irs[1];
    assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()));
    // Third-octave band levels across the playing range follow the radiation target
    // within a soundboard's typical scatter.
    let n = l.len();
    let mut dev = Vec::new();
    let mut f = 125.0_f32;
    while f < 6000.0 {
        let mut e = 0.0_f32;
        let mut count = 0;
        let mut g = f * 0.891;
        while g < f * 1.122 {
            let w = TAU * g / sr;
            let (mut re, mut im) = (0.0_f32, 0.0_f32);
            for (i, &x) in l.iter().enumerate().take(n) {
                re += x * (w * i as f32).cos();
                im -= x * (w * i as f32).sin();
            }
            e += re * re + im * im;
            count += 1;
            g *= 1.01;
        }
        let level = 10.0 * (e / count as f32).log10();
        dev.push(level - 20.0 * radiation_target(f).log10());
        f *= 1.26;
    }
    let mean = dev.iter().sum::<f32>() / dev.len() as f32;
    for d in &dev {
        assert!(
            (d - mean).abs() < 9.0,
            "board band deviates {:.1} dB",
            d - mean
        );
    }
}

#[test]
fn verify_piano_bass_has_phantom_partials_at_fortissimo() {
    use sound_hall_core::piano::{NoteParams, PianoNote, PianoVoicing};
    use sound_hall_core::SynthEngineKind;
    let sr = 44100.0_f32;
    let SynthEngineKind::HammeredString(hp) = get_preset(0).patch else {
        panic!("program 0 must be the modal piano");
    };
    let voicing = PianoVoicing::from_params(&hp);
    let render = |vel: f32, phantoms: bool| -> Vec<f32> {
        let mut p = NoteParams::new(21, vel, &voicing, sr);
        if !phantoms {
            p.phantom_gain = 0.0;
        }
        let mut n = PianoNote::new(p, sr);
        (0..(0.5 * sr) as usize).map(|_| n.tick(1.0)).collect()
    };
    let level = |vel: f32| {
        let with = render(vel, true);
        let without = render(vel, false);
        let d: Vec<f32> = with.iter().zip(&without).map(|(a, b)| a - b).collect();
        20.0 * (rms(&d) / rms(&without)).log10()
    };
    let ff = level(1.0);
    let mf = level(0.6);
    assert!((-40.0..-20.0).contains(&ff), "A0 ff phantoms at {ff:.1} dB");
    assert!(
        mf < ff - 6.0,
        "phantoms must grow with force ({mf:.1} vs {ff:.1} dB)"
    );
}

#[test]
fn plucked_string_release_after_long_hold_fades_smoothly() {
    let sr = 44100.0;
    let mut engine = SoundHallEngine::new(sr);
    engine.set_reverb_mix(0.0);
    engine.set_chorus_mix(0.0);
    // Program 24 = Acoustic Guitar (Nylon) -> PluckedString
    engine.program_change(0, 24);
    engine.note_on(0, 52, 110);

    // Hold for 0.8s (longer than release_damping * 4.5).
    let mut hold = vec![0.0_f32; (0.8 * sr) as usize * 2];
    engine.render_stereo(&mut hold);
    assert!(
        engine.active_voice_count() >= 1,
        "guitar voice should still be ringing during hold"
    );

    // Release and verify it fades rather than vanishing on the first sample.
    engine.note_off(0, 52);
    let mut tail = vec![0.0_f32; (0.03 * sr) as usize * 2];
    engine.render_stereo(&mut tail);
    assert!(
        rms(&tail) > 1e-4,
        "plucked release after long hold must not cut to zero immediately (rms={})",
        rms(&tail)
    );
}

#[test]
fn piano_program_change_before_retrigger_switches_instrument() {
    let sr = 44100.0;
    let mut engine = SoundHallEngine::new(sr);
    engine.set_reverb_mix(0.0);
    engine.set_chorus_mix(0.0);

    // Play piano on ch 0, note 60, then switch to Violin (40) and re-trigger note 60.
    engine.program_change(0, 0);
    engine.note_on(0, 60, 100);
    let mut buf = vec![0.0_f32; (0.1 * sr) as usize * 2];
    engine.render_stereo(&mut buf);

    engine.program_change(0, 40);
    engine.note_on(0, 60, 100);
    // After 10ms the old piano voice has faded out via steal and the new violin voice is active.
    let mut settle = vec![0.0_f32; (0.02 * sr) as usize * 2];
    engine.render_stereo(&mut settle);
    assert_eq!(engine.active_voice_count(), 1);
    let mut sustain = vec![0.0_f32; (0.4 * sr) as usize * 2];
    engine.render_stereo(&mut sustain);
    assert!(rms(&sustain) > 1e-3);
}

#[test]
fn room_ir_with_coincident_mics_is_finite() {
    let mut spec = sound_hall_core::dsp::room::RoomSpec::concert_hall(0.5, 0.35);
    spec.mic_spacing = 0.0;
    let ir = sound_hall_core::dsp::room::room_ir(&spec, 44100.0);
    for src in &ir.ir {
        for ch in src {
            assert!(!ch.is_empty());
            assert!(
                ch.iter().all(|s| s.is_finite()),
                "coincident mic IR must be finite"
            );
        }
    }
}

#[test]
fn score_mid_song_tempo_change_is_monotonic() {
    let src = "tempo 120\ntrack Lead ch=0 program=0\no4 l4 c d\ntempo 60\ne f\n";
    let song = parse_score(src).expect("valid score with mid-song tempo change");
    let note_on_times: Vec<f64> = song
        .events
        .iter()
        .filter_map(|e| match e.event {
            sound_hall_core::MidiEvent::NoteOn { .. } => Some(e.time_sec),
            _ => None,
        })
        .collect();
    assert_eq!(note_on_times.len(), 4);
    assert!((note_on_times[0] - 0.0).abs() < 1e-6);
    assert!((note_on_times[1] - 0.5).abs() < 1e-6);
    assert!((note_on_times[2] - 1.0).abs() < 1e-6);
    assert!((note_on_times[3] - 2.0).abs() < 1e-6);
}

#[test]
fn smf_parser_stays_in_sync_across_system_common_messages() {
    // Minimal Format 0 SMF containing:
    // delta=0, NoteOn ch0 60 100
    // delta=0, 0xF2 (Song Position Pointer, 2 data bytes: 0x01, 0x02)
    // delta=0, 0xF3 (Song Select, 1 data byte: 0x05)
    // delta=96, NoteOff ch0 60 0
    // delta=0, EndOfTrack
    let track_data: Vec<u8> = vec![
        0x00, 0x90, 60, 100, 0x00, 0xF2, 0x01, 0x02, 0x00, 0xF3, 0x05, 0x60, 0x80, 60, 0x00, 0x00,
        0xFF, 0x2F, 0x00,
    ];
    let mut smf = Vec::new();
    smf.extend_from_slice(b"MThd");
    smf.extend_from_slice(&6u32.to_be_bytes());
    smf.extend_from_slice(&0u16.to_be_bytes()); // format 0
    smf.extend_from_slice(&1u16.to_be_bytes()); // 1 track
    smf.extend_from_slice(&96u16.to_be_bytes()); // 96 ppq
    smf.extend_from_slice(b"MTrk");
    smf.extend_from_slice(&(track_data.len() as u32).to_be_bytes());
    smf.extend_from_slice(&track_data);

    let song = parse_smf(&smf).expect("SMF with system common messages must parse cleanly");
    let note_ons = song
        .events
        .iter()
        .filter(|e| matches!(e.event, sound_hall_core::MidiEvent::NoteOn { note: 60, .. }))
        .count();
    let note_offs = song
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                sound_hall_core::MidiEvent::NoteOff { note: 60, .. }
            )
        })
        .count();
    assert_eq!(note_ons, 1);
    assert_eq!(note_offs, 1);
}

#[test]
fn verify_orchestra_and_jazz_banks_select_and_voices() {
    use sound_hall_core::{
        bank_presets, jazz_presets, orchestra_presets, JAZZ_BANK, ORCHESTRA_BANK,
    };
    let sr = 44100.0_f32;

    let gm_median = {
        let mut v: Vec<f32> = [0u8, 24, 40, 56, 73, 116]
            .iter()
            .map(|&p| short_term_db(&render_dry_note(p, representative_pitch(p), 100, 0.6)))
            .collect();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };

    for (label, bank, list) in [
        (
            "オーケストラ",
            ORCHESTRA_BANK,
            orchestra_presets().as_slice(),
        ),
        ("ジャズ", JAZZ_BANK, jazz_presets().as_slice()),
    ] {
        assert_eq!(bank_presets(bank).len(), list.len());
        for preset in list {
            let (lo, hi) = preset.pitch_range;
            let note = ((lo as u16 + hi as u16) / 2) as u8;
            let mut engine = SoundHallEngine::new(sr);
            engine.set_reverb_mix(0.0);
            engine.set_chorus_mix(0.0);
            engine.select_bank_program(0, bank, preset.program);
            engine.note_on(0, note, 100);
            let mut buf = vec![0.0_f32; (0.6 * sr) as usize * 2];
            engine.render_stereo(&mut buf);
            assert!(
                buf.iter().all(|s| s.is_finite()),
                "{label} #{} ({}) produced NaN/Inf",
                preset.program,
                preset.name_en
            );
            assert!(
                peak(&buf) <= 1.0001,
                "{label} #{} ({}) clipped: peak={}",
                preset.program,
                preset.name_en,
                peak(&buf)
            );
            let level = short_term_db(&buf);
            assert!(
                (level - gm_median).abs() < 6.0,
                "{label} #{} ({}) is {:+.1} dB from the GM median",
                preset.program,
                preset.name_en,
                level - gm_median
            );
        }
    }

    // Verify showcase scores for Bank 2 and Bank 3 parse and render cleanly
    for path in [
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/symphonic_overture.shs"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/midnight_jazz_club.shs"
        ),
    ] {
        let content = std::fs::read_to_string(path).expect("showcase score readable");
        let song = parse_score(&content).expect("showcase score parses");
        assert!(song.duration_secs > 5.0 && !song.events.is_empty());
        let mut engine = SoundHallEngine::new(22050.0);
        let samples = MidiSequencer::render_to_buffer(&song, &mut engine, 0.4);
        assert!(samples.iter().all(|s| s.is_finite()));
        assert!(rms(&samples) > 0.01);
    }
}

#[test]
fn midnight_jazz_piano_ends_in_its_written_register() {
    use sound_hall_core::MidiEvent;

    let song = parse_score(include_str!("../../../examples/midnight_jazz_club.shs"))
        .expect("showcase score parses");
    let piano_notes: Vec<u8> = song
        .events
        .iter()
        .filter_map(|timed| match timed.event {
            MidiEvent::NoteOn {
                channel: 2, note, ..
            } => Some(note),
            _ => None,
        })
        .collect();

    // The three C7 chords must not lower the track's octave.
    assert!(piano_notes.iter().all(|note| (48..=65).contains(note)));
    assert!(piano_notes.ends_with(&[53, 57, 60, 64]));
}

#[test]
fn verify_synth_engine_presets_match_decided_scope() {
    use sound_hall_core::dsp::waveguide::WindType;
    use sound_hall_core::{jazz_presets, SynthEngineKind};

    // GM 61 Brass Section: lip-reed wind section with multiple detuned players.
    let SynthEngineKind::WindBore(brass_section) = &get_preset(61).patch else {
        panic!("GM 61 Brass Section must be a WindBore preset");
    };
    assert_eq!(brass_section.wind_type, WindType::LipReed);
    assert!(
        brass_section.section_voices >= 3,
        "Brass Section needs a multi-player section, got {}",
        brass_section.section_voices
    );
    assert!(brass_section.section_detune_cents > 0.0);

    // The Jazz bank's Big Band Brass Section follows the same physical section model.
    let SynthEngineKind::WindBore(jazz_brass) = &jazz_presets()[16].patch else {
        panic!("Jazz Big Band Brass Section must be a WindBore preset");
    };
    assert_eq!(jazz_brass.wind_type, WindType::LipReed);
    assert!(jazz_brass.section_voices >= 3);

    // GM 4 Electric Piano 1: physical tine + tonebar modal model.
    let SynthEngineKind::ModalPercussion(ep1) = &get_preset(4).patch else {
        panic!("GM 4 Electric Piano 1 must be a ModalPercussion preset");
    };
    assert!(!ep1.modes.is_empty());

    // Synth-labelled presets intentionally stay on their synth engines.
    assert!(matches!(
        get_preset(62).patch,
        SynthEngineKind::FormantSubtractive(_)
    ));
    assert!(matches!(
        get_preset(63).patch,
        SynthEngineKind::FormantSubtractive(_)
    ));
    assert!(matches!(get_preset(5).patch, SynthEngineKind::Fm4Op(_)));

    // Both physicalized presets render finite, audible, non-clipping audio.
    for &program in &[61u8, 4] {
        for vel in [40u8, 100, 127] {
            let buf = render_dry_note(program, representative_pitch(program), vel, 0.6);
            assert!(
                buf.iter().all(|s| s.is_finite()),
                "GM #{program} produced non-finite audio at velocity {vel}"
            );
            let max_peak = peak(&buf);
            assert!(
                max_peak <= 1.0001,
                "GM #{program} clipped at velocity {vel}: peak={max_peak}"
            );
            let level = rms(&buf);
            assert!(
                level > 0.002,
                "GM #{program} is silent at velocity {vel}: rms={level}"
            );
        }
    }
}

#[test]
fn rhodes_held_c4_does_not_cut_off_at_a_zero_crossing() {
    let samples = render_dry_note(4, 60, 100, 5.0);
    let window = |start: f32, end: f32| {
        rms(&samples[(start * 44100.0) as usize * 2..(end * 44100.0) as usize * 2])
    };
    let before = window(2.30, 2.45);
    let after = window(2.60, 2.75);
    assert!(
        before > 1e-5 && after > before * 0.15,
        "before={before} after={after}"
    );
}

#[test]
fn modal_voices_are_reclaimed_after_release_or_natural_decay() {
    let mut engine = SoundHallEngine::new(44100.0);
    engine.set_reverb_mix(0.0);
    engine.set_chorus_mix(0.0);
    engine.program_change(0, 4);
    engine.note_on(0, 60, 100);
    let mut sustain = vec![0.0; 44100];
    engine.render_stereo(&mut sustain);
    engine.note_off(0, 60);
    let mut tail = vec![0.0; 44100 * 2];
    engine.render_stereo(&mut tail);
    assert!(rms(&tail[..4410]) > 1e-4);
    assert_eq!(engine.active_voice_count(), 0);

    engine.program_change(0, 9);
    engine.note_on(0, 84, 100);
    let mut decay = vec![0.0; 44100 * 2];
    for _ in 0..20 {
        if engine.active_voice_count() == 0 {
            break;
        }
        engine.render_stereo(&mut decay);
    }
    assert_eq!(engine.active_voice_count(), 0);
}

#[test]
fn physical_brass_section_renders_a_held_six_note_chord() {
    let mut engine = SoundHallEngine::new(44100.0);
    engine.set_reverb_mix(0.0);
    engine.set_chorus_mix(0.0);
    engine.program_change(0, 61);
    let notes = [48, 55, 60, 64, 67, 72];
    for note in notes {
        engine.note_on(0, note, 100);
    }
    let mut samples = vec![0.0; 44100 * 2];
    engine.render_stereo(&mut samples);
    assert!(samples.iter().all(|s| s.is_finite()));
    assert!(rms(&samples[44100..]) > 0.002);
    assert_eq!(engine.active_voice_count(), notes.len());
    for note in notes {
        engine.note_off(0, note);
    }
    engine.render_stereo(&mut samples);
    assert_eq!(engine.active_voice_count(), 0);
}
