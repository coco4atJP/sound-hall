//! Machine interface. Success writes one JSON document to stdout. Errors write
//! one diagnostic to stderr with an optional 1-based line and a nonzero status.
use sound_hall_core::{
    all_bank_presets, all_drums,
    analysis::{analyze, match_gain_db},
    parse_score, parse_smf,
    session::{is_session, parse_session, patch_json, preset, preset_json, quote, Session},
    synth::design::edit_patch,
    write_wav_f32, write_wav_i16, MasterDynamics, MidiEvent, MidiSequencer, MidiSong,
    SoundHallEngine,
};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::Path,
    process,
};

const HELP: &str = r#"sound-hall agent list
sound-hall agent patch BANK:PROGRAM [key=value ...]
sound-hall agent check INPUT [--events] [--solo ID]
sound-hall agent render INPUT [-o take.wav] [--float] [--sample-rate 48000]
    [--solo ID] [--from SEC] [--until SEC] [--tail 4] [--voices 96]
    [--room-size 0.78] [--damp 0.38] [--reverb 0.48] [--chorus MIX]
    [--master transparent|gentle|limiter]
    [--target-lufs LUFS] [--peak-db DBTP]
INPUT is .shp, .shs, .mid or '-' for stdin. Without -o, render only returns measurements.
Example session (see docs/agent.md):
session 1
tempo 0 100
track glass 0 0:5
patch op2.ratio=3
curve expression 0=70 4=110
note 0 4 C4,E4,B4 88"#;

struct Diagnostic {
    message: String,
    line: Option<usize>,
}

impl From<String> for Diagnostic {
    fn from(message: String) -> Self {
        Self {
            message,
            line: None,
        }
    }
}

impl From<sound_hall_core::ScoreError> for Diagnostic {
    fn from(e: sound_hall_core::ScoreError) -> Self {
        Self {
            message: e.message,
            line: Some(e.line),
        }
    }
}

pub fn run(args: &[String]) {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
        println!("{HELP}");
        return;
    }
    match execute(args) {
        Ok(json) => println!("{json}"),
        Err(e) => {
            eprintln!(
                r#"{{"error":{},"line":{}}}"#,
                quote(&e.message),
                e.line.map_or("null".into(), |x| x.to_string())
            );
            process::exit(2);
        }
    }
}

pub fn prepare(s: Session, engine: &mut SoundHallEngine) -> Result<MidiSong, String> {
    let (song, patches) = s.into_playback();
    for (i, patch) in patches.into_iter().enumerate() {
        if let Some(p) = patch {
            engine.set_patch(i as u8, p)?;
        }
    }
    Ok(song)
}

fn execute(args: &[String]) -> Result<String, Diagnostic> {
    match args[0].as_str() {
        "list" if args.len() == 1 => {
            let presets = all_bank_presets()
                .map(preset_json)
                .collect::<Vec<_>>()
                .join(",");
            let drums = all_drums()
                .iter()
                .map(|d| {
                    format!(
                        r#"{{"note":{},"name":{},"name_ja":{}}}"#,
                        d.note,
                        quote(d.name_en),
                        quote(d.name_ja)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            Ok(format!(r#"{{"presets":[{presets}],"drums":[{drums}]}}"#))
        }
        "patch" if args.len() >= 2 => {
            let mut p = preset(&args[1])?;
            for pair in &args[2..] {
                let (key, val) = pair
                    .split_once('=')
                    .ok_or_else(|| format!("expected parameter=value, got {pair}"))?;
                edit_patch(
                    &mut p,
                    key,
                    val.parse().map_err(|_| format!("invalid number '{val}'"))?,
                )?;
            }
            Ok(patch_json(&p))
        }
        "check" | "render" if args.len() >= 2 => {
            let render = args[0] == "render";
            let opts = Options::parse(&args[2..], render)?;
            let mut s = read_score(&args[1])?;
            if let Some(id) = opts.solo {
                if s.tracks.is_empty() {
                    return Err("solo requires a .shp session".to_string().into());
                }
                s.solo(id)?;
            }
            if render {
                if let Some(path) = opts.out {
                    if args[1] != "-"
                        && path.exists()
                        && path.canonicalize().ok() == Path::new(&args[1]).canonicalize().ok()
                    {
                        return Err("refusing to overwrite input score".to_string().into());
                    }
                }
                Ok(bounce(s, opts)?)
            } else {
                Ok(summary(&s, opts.events))
            }
        }
        _ => Err("invalid arguments, see 'sound-hall agent help'"
            .to_string()
            .into()),
    }
}

fn read_score(input: &str) -> Result<Session, Diagnostic> {
    let mut data = Vec::new();
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(input).map_err(|e| format!("read {input}: {e}"))?)
    };
    const MAX: u64 = 16 * 1024 * 1024;
    reader
        .take(MAX + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > MAX as usize {
        return Err("input over 16 MiB".to_string().into());
    }
    let song = if data.starts_with(b"MThd") {
        parse_smf(&data).map_err(|e| e.to_string())?
    } else {
        let text = std::str::from_utf8(&data).map_err(|e| e.to_string())?;
        if is_session(text) || input.to_ascii_lowercase().ends_with(".shp") {
            return Ok(parse_session(text)?);
        }
        parse_score(text)?
    };
    if !song.duration_secs.is_finite() || song.events.iter().any(|ev| !ev.time_sec.is_finite()) {
        return Err("input contains non-finite event times".to_string().into());
    }
    Ok(Session {
        song,
        patches: [None; 16],
        tracks: vec![],
    })
}

fn event_json(event: &MidiEvent) -> String {
    match event {
        MidiEvent::NoteOn {
            channel,
            note,
            velocity,
        } => format!(r#""on",{channel},{note},{velocity}"#),
        MidiEvent::NoteOff { channel, note } => format!(r#""off",{channel},{note}"#),
        MidiEvent::ControlChange { channel, cc, value } => {
            format!(r#""cc",{channel},{cc},{value}"#)
        }
        MidiEvent::PitchBend {
            channel,
            value_14bit,
        } => format!(r#""bend",{channel},{value_14bit}"#),
        MidiEvent::ProgramChange { channel, program } => {
            format!(r#""program",{channel},{program}"#)
        }
        MidiEvent::AllNotesOff { channel } => format!(r#""notes_off",{channel}"#),
        MidiEvent::AllSoundOff { channel } => format!(r#""sound_off",{channel}"#),
    }
}

fn summary(s: &Session, events: bool) -> String {
    let tracks = s
        .tracks
        .iter()
        .map(|t| {
            let patch = t.instrument.as_ref().map_or_else(
                || quote("drums"),
                |p| {
                    if events {
                        patch_json(p)
                    } else {
                        preset_json(p)
                    }
                },
            );
            format!(
                r#"{{"id":{},"channel":{},"instrument":{},"notes":{},"custom":{}}}"#,
                quote(&t.id),
                t.channel,
                patch,
                t.notes,
                s.patches[t.channel as usize].is_some()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let mut out = format!(
        r#"{{"duration_secs":{},"event_count":{},"track_count":{},"session_tracks":[{}]"#,
        s.song.duration_secs,
        s.song.events.len(),
        s.song.track_names.len(),
        tracks
    );
    if events {
        out.push_str(",\"events\":[");
        for (i, e) in s.song.events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            use std::fmt::Write;
            write!(out, "[{},{}]", e.time_sec, event_json(&e.event)).unwrap();
        }
        out.push(']');
    }
    out.push('}');
    out
}

struct Options<'a> {
    out: Option<&'a Path>,
    solo: Option<&'a str>,
    sr: u32,
    voices: usize,
    float: bool,
    from: f64,
    until: Option<f64>,
    tail: f64,
    target: Option<f64>,
    peak: Option<f64>,
    reverb: Option<f32>,
    size: Option<f32>,
    damp: Option<f32>,
    chorus: Option<f32>,
    master: MasterDynamics,
    events: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String], render: bool) -> Result<Self, String> {
        let mut o = Self {
            out: None,
            solo: None,
            sr: 48000,
            voices: 96,
            float: false,
            from: 0.0,
            until: None,
            tail: sound_hall_core::DEFAULT_TAIL_SECONDS,
            target: None,
            peak: None,
            reverb: None,
            size: None,
            damp: None,
            chorus: None,
            master: MasterDynamics::default(),
            events: false,
        };
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let mut value = || {
                it.next()
                    .map(String::as_str)
                    .ok_or_else(|| format!("missing value for {flag}"))
            };
            let num = |s: &str, lo: f64, hi: f64| {
                s.parse::<f64>()
                    .ok()
                    .filter(|v| (lo..=hi).contains(v))
                    .ok_or_else(|| format!("{flag} expects a number in {lo}..={hi}"))
            };
            match flag.as_str() {
                "--solo" => o.solo = Some(value()?),
                "--events" if !render => o.events = true,
                _ if !render => return Err(format!("unknown check option {flag}")),
                "--out" | "-o" => o.out = Some(Path::new(value()?)),
                "--float" => o.float = true,
                "--sample-rate" => {
                    o.sr = value()?
                        .parse()
                        .ok()
                        .filter(|v| (8000..=192000).contains(v))
                        .ok_or("sample rate must be an integer in 8000..=192000")?
                }
                "--voices" => {
                    o.voices = value()?
                        .parse()
                        .ok()
                        .filter(|v| (4..=256).contains(v))
                        .ok_or("voices must be an integer in 4..=256")?
                }
                "--from" => o.from = num(value()?, 0.0, 1800.0)?,
                "--until" => o.until = Some(num(value()?, 0.0, 1800.0)?),
                "--tail" => o.tail = num(value()?, 0.1, 60.0)?,
                "--target-lufs" => o.target = Some(num(value()?, -70.0, 0.0)?),
                "--peak-db" => o.peak = Some(num(value()?, -24.0, 0.0)?),
                "--reverb" => o.reverb = Some(num(value()?, 0.0, 1.0)? as f32),
                "--room-size" => o.size = Some(num(value()?, 0.1, 0.96)? as f32),
                "--damp" => o.damp = Some(num(value()?, 0.0, 0.95)? as f32),
                "--chorus" => o.chorus = Some(num(value()?, 0.0, 1.0)? as f32),
                "--master" => {
                    o.master = match value()? {
                        "transparent" => MasterDynamics::Transparent,
                        "limiter" => MasterDynamics::LimiterOnly,
                        "gentle" => MasterDynamics::Gentle,
                        m => return Err(format!("unknown master {m}")),
                    }
                }
                _ => return Err(format!("unknown render option {flag}")),
            }
        }
        Ok(o)
    }
}

fn bounce(s: Session, o: Options<'_>) -> Result<String, String> {
    let length = (s.song.duration_secs + o.tail).min(o.until.unwrap_or(f64::INFINITY));
    if !length.is_finite() || length > MidiSequencer::MAX_RENDER_SECONDS {
        return Err("render exceeds 30 minutes including tail; specify --until".into());
    }
    let sr = f64::from(o.sr);
    let from = (o.from * sr).round() as usize;
    let frames = ((s.song.duration_secs + o.tail) * sr).ceil() as usize;
    let until = o
        .until
        .map_or(frames, |v| frames.min((v * sr).round() as usize));
    if until <= from {
        return Err("empty time range".into());
    }
    if until > 134_217_728 {
        return Err("render buffer exceeds 1 GiB; lower sample rate or specify --until".into());
    }
    let mut engine = SoundHallEngine::with_polyphony(o.sr as f32, o.voices);
    engine.set_master_dynamics(o.master);
    if o.size.is_some() || o.damp.is_some() {
        engine.set_room(
            o.size.unwrap_or(engine.room_size()),
            o.damp.unwrap_or(engine.room_damp()),
        );
    }
    if let Some(mix) = o.reverb {
        engine.set_reverb_mix(mix);
    }
    if let Some(mix) = o.chorus {
        engine.set_chorus_mix(mix);
    }
    let song = prepare(s, &mut engine)?;
    // Always roll from frame zero: attacks, controllers, ringing strings and
    // convolution history must match the corresponding region of a full take.
    let mut buffer =
        MidiSequencer::render_to_buffer_with_max_secs(&song, &mut engine, o.tail, length);
    let samples = &mut buffer[2 * from..2 * until];
    if samples.iter().any(|v| !v.is_finite()) {
        return Err("non-finite sample from synthesizer".into());
    }
    let mut gain_db = 0.0;
    let mut capped = false;
    if o.target.is_some() || o.peak.is_some() {
        (gain_db, capped) = match_gain_db(samples, o.sr, o.target, o.peak.unwrap_or(-1.0))
            .ok_or("LUFS target unreachable on silence, below the loudness gate or under 400 ms")?;
        let scale = 10f64.powf(gain_db / 20.0) as f32;
        for sample in samples.iter_mut() {
            *sample *= scale;
        }
    }
    if !o.float {
        // Measure the samples that will actually be delivered by our PCM16 writer.
        for v in samples.iter_mut() {
            *v = (*v * 32767.0).round() / 32767.0;
        }
    }
    // Largest adjacent-sample change, per channel. A useful audition
    // location for clicks, though a percussion hit can also be the maximum.
    // Exclude the splice from silence on cropped takes.
    let mut step = 0.0_f32;
    let mut step_at = None;
    for (i, pair) in samples.as_chunks::<2>().0.windows(2).enumerate() {
        let [a, b] = [pair[0], pair[1]];
        let delta = (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
        if delta > step {
            step = delta;
            step_at = Some(from + i + 1);
        }
    }
    let step_at = step_at.map_or_else(|| "null".into(), |i| i.to_string());
    let report = analyze(samples, o.sr);
    if let Some(path) = o.out {
        let mut writer = BufWriter::new(
            File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?,
        );
        if o.float {
            write_wav_f32(&mut writer, o.sr, 2, samples)
        } else {
            write_wav_i16(&mut writer, o.sr, 2, samples, false)
        }
        .and_then(|_| writer.flush())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    let output = o
        .out
        .map_or_else(|| "null".into(), |p| quote(&p.to_string_lossy()));
    let format = if o.float { "float32" } else { "pcm16" };
    Ok(format!(
        r#"{{"output":{output},"format":"{format}","start_frame":{from},"gain_db":{gain_db},"peak_capped":{capped},"hall":{{"size":{},"damp":{},"mix":{},"tail_seconds":{}}},"max_step":{step},"max_step_frame":{step_at},"limiter_min_gain":{},"limiter_active_fraction":{},"audio":{}}}"#,
        engine.room_size(),
        engine.room_damp(),
        engine.reverb_mix(),
        o.tail,
        engine.limiter_min_gain(),
        engine.limiter_active_fraction(),
        report.to_json()
    ))
}
