use super::{Clip, Note, Performance, Track};
use crate::{bank_presets, PresetMetadata, ScoreError};
use std::collections::BTreeMap;

type Parse<T> = Result<T, String>;
const MAX_BEATS: f64 = 100_000.0;
const MAX_NOTES: usize = 128_000;

pub fn is_session(source: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .is_some_and(|line| line.split_whitespace().next() == Some("session"))
}

/// Exact IDs only. Unlike the MIDI API, sessions never silently fall back to GM.
pub fn preset(id: &str) -> Parse<PresetMetadata> {
    let (bank, program) = id.split_once(':').unwrap_or(("0", id));
    let b = integer(bank, 0, 3)? as u8;
    let p = integer(program, 0, 127)? as usize;
    bank_presets(b)
        .get(p)
        .copied()
        .ok_or_else(|| format!("no preset {id}"))
}

fn numeric(s: &str, low: f64, high: f64) -> Parse<f64> {
    s.parse()
        .ok()
        .filter(|v| (low..=high).contains(v))
        .ok_or_else(|| format!("expected a number in {low}..={high}, got '{s}'"))
}

fn integer(s: &str, low: i32, high: i32) -> Parse<i32> {
    s.parse()
        .ok()
        .filter(|v| (low..=high).contains(v))
        .ok_or_else(|| format!("expected an integer in {low}..={high}, got '{s}'"))
}

fn beat(s: &str) -> Parse<f64> {
    numeric(s, 0.0, MAX_BEATS)
}

fn pitch(s: &str) -> Parse<u8> {
    if let Ok(n) = integer(s, 0, 127) {
        return Ok(n as u8);
    }
    let bad = || format!("invalid pitch '{s}' (use C4, F#3, Bb2 or 0..127)");
    let mut chars = s.chars();
    let key = match chars.next().ok_or_else(bad)?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return Err(bad()),
    };
    let octave = chars.as_str();
    let (acc, octave) = if let Some(rest) = octave.strip_prefix('#') {
        (1, rest)
    } else if let Some(rest) = octave.strip_prefix('b') {
        (-1, rest)
    } else {
        (0, octave)
    };
    let n = (integer(octave, -1, 9).map_err(|_| bad())? + 1) * 12 + key + acc;
    if !(0..=127).contains(&n) {
        return Err(bad());
    }
    Ok(n as u8)
}

fn assignment(s: &str) -> Parse<(&str, &str)> {
    s.split_once('=')
        .ok_or_else(|| format!("expected key=value, got '{s}'"))
}

fn options<'a>(fields: &[&'a str]) -> Parse<BTreeMap<&'a str, &'a str>> {
    let mut values = BTreeMap::new();
    for s in fields {
        let (key, value) = assignment(s)?;
        if values.insert(key, value).is_some() {
            return Err(format!("duplicate option '{key}'"));
        }
    }
    Ok(values)
}

fn track(id: &str, ch: &str, program: &str, fields: &[&str]) -> Parse<Track> {
    let channel = integer(ch, 0, 15)? as u8;
    let base = match (channel, program) {
        (9, "drums") => None,
        (9, _) | (_, "drums") => return Err("channel 9 is reserved for 'drums'".into()),
        _ => Some(preset(program)?),
    };
    let mut t = Track {
        id: id.into(),
        channel,
        base,
        ..Track::default()
    };
    for (key, v) in options(fields)? {
        if key == "bend_range" && channel != 9 {
            t.bend_range = Some(integer(v, 1, 24)? as u8);
        } else {
            let cc = controller(key, channel)?;
            if !matches!(cc, 7 | 10 | 11 | 16 | 91 | 93) {
                return Err(format!("use 'step' or 'curve' for {key}"));
            }
            t.mix.push((cc, integer(v, 0, 127)? as u8));
        }
    }
    Ok(t)
}

// 128 denotes the separate, 14-bit bend lane.
pub(super) const BEND: u8 = 128;
fn controller(name: &str, ch: u8) -> Parse<u8> {
    match name {
        "volume" => Ok(7),
        "pan" => Ok(10),
        "expression" => Ok(11),
        "depth" => Ok(16),
        "reverb" => Ok(91),
        "chorus" if ch != 9 => Ok(93),
        "sustain" if ch != 9 => Ok(64),
        "modulation" if ch != 9 => Ok(1),
        "bend" if ch != 9 => Ok(BEND),
        "timbre" if ch != 9 => Ok(74),
        _ => Err(format!(
            "unknown or unsupported control '{name}' on channel {ch}"
        )),
    }
}

fn automation(
    track: &mut Track,
    name: &str,
    points: &[&str],
    linear: bool,
    line: usize,
) -> Parse<()> {
    let cc = controller(name, track.channel)?;
    if linear && cc == 64 {
        return Err("use 'step sustain' for the pedal".into());
    }
    if track.lanes.contains_key(&cc) {
        return Err(format!("duplicate {name} lane"));
    }
    let mut knots = Vec::new();
    let mut last = -1.0;
    for point in points {
        let (at, val) = assignment(point)?;
        let time = beat(at)?;
        if time <= last {
            return Err(format!("{name} positions must increase"));
        }
        last = time;
        let v = if cc == BEND {
            let range = f64::from(track.bend_range.unwrap_or(2)) * 100.0;
            8192.0 + 8192.0 * numeric(val, -range, range)? / range
        } else {
            numeric(val, 0.0, 127.0)?
        };
        knots.push((time, v));
    }
    if knots.is_empty() || (linear && knots.len() < 2) {
        return Err("expected beat=value points (at least two for a curve)".into());
    }
    if cc == 64 && knots.last().unwrap().1.round() >= 64.0 {
        return Err("sustain must end pedal-up (value < 64)".into());
    }
    track.lanes.insert(
        cc,
        super::Lane {
            line,
            linear,
            knots,
        },
    );
    Ok(())
}

fn play(
    track: &mut Track,
    clip: &Clip,
    start: f64,
    fields: &[&str],
    line: usize,
    budget: &mut usize,
) -> Parse<()> {
    let (mut repeat, mut transpose, mut stretch, mut velocity) = (1, 0, 1.0, 1.0);
    for (key, v) in options(fields)? {
        match key {
            "repeat" => repeat = integer(v, 1, 4096)? as usize,
            "transpose" => transpose = integer(v, -127, 127)?,
            "stretch" => stretch = numeric(v, 0.001, 1000.0)?,
            "velocity" => velocity = numeric(v, 0.001, 127.0)?,
            _ => return Err(format!("unknown play option '{key}'")),
        }
    }
    if clip.notes.is_empty() {
        return Err("empty clip".into());
    }
    *budget = budget
        .checked_sub(clip.notes.len().saturating_mul(repeat))
        .ok_or("too many expanded notes")?;
    for i in 0..repeat {
        for n in &clip.notes {
            let key = n.key as i32 + transpose;
            let vel = (n.velocity as f64 * velocity).round();
            if !(0..=127).contains(&key) || !(1.0..=127.0).contains(&vel) {
                return Err(format!(
                    "transformed note from line {} out of MIDI range (key {key}, velocity {vel})",
                    n.line
                ));
            }
            let at = start + (i as f64 * clip.length + n.at) * stretch;
            track.notes.push(Note {
                line,
                at,
                duration: n.duration * stretch,
                key: key as u8,
                velocity: vel as u8,
            });
        }
    }
    track.end = track.end.max(start + repeat as f64 * clip.length * stretch);
    Ok(())
}

struct Parser<'a> {
    version: bool,
    clips: BTreeMap<&'a str, Clip>,
    current_clip: Option<&'a str>,
    project: Performance,
    budget: usize,
}

impl<'a> Parser<'a> {
    fn line(&mut self, words: &[&'a str], line: usize) -> Parse<()> {
        if !self.version {
            if words != ["session", "1"] {
                return Err("expected 'session 1'".into());
            }
            self.version = true;
            return Ok(());
        }
        let p = &mut self.project;
        let in_header = p.tracks.is_empty() && self.current_clip.is_none();
        match words {
            ["tempo", at, bpm] | ["tempo", at, bpm, "ramp"] if in_header => {
                p.tempo
                    .insert(beat(at)?, numeric(bpm, 1.0, 1000.0)?, words.len() == 4)?;
            }
            ["end", v] if in_header && p.end.is_none() => p.end = Some(beat(v)?),
            ["clip", id, len] if p.tracks.is_empty() => {
                if self.clips.contains_key(id) {
                    return Err(format!("duplicate clip '{id}'"));
                }
                self.clips.insert(
                    id,
                    Clip {
                        length: numeric(len, 0.0001, MAX_BEATS)?,
                        notes: Vec::new(),
                    },
                );
                self.current_clip = Some(id);
            }
            ["track", id, ch, program, opts @ ..] => {
                let t = track(id, ch, program, opts)?;
                if p.tracks
                    .iter()
                    .any(|old| old.id == *id || old.channel == t.channel)
                {
                    return Err(format!(
                        "track ID and channel must be unique ('{id}', {ch})"
                    ));
                }
                self.current_clip = None;
                p.tracks.push(t);
            }
            ["note", at, dur, keys, vel] => {
                let at = beat(at)?;
                let duration = numeric(dur, 0.0001, MAX_BEATS)?;
                let velocity = integer(vel, 1, 127)? as u8;
                let dest = if let Some(name) = self.current_clip {
                    let clip = self.clips.get_mut(name).unwrap();
                    if at >= clip.length {
                        return Err(format!("start outside clip '{name}'"));
                    }
                    &mut clip.notes
                } else {
                    &mut p
                        .tracks
                        .last_mut()
                        .ok_or("declare a clip or track before notes")?
                        .notes
                };
                for key in keys.split(',') {
                    self.budget = self.budget.checked_sub(1).ok_or("too many notes")?;
                    dest.push(Note {
                        line,
                        at,
                        duration,
                        key: pitch(key)?,
                        velocity,
                    });
                }
            }
            _ => {
                let t = p
                    .tracks
                    .last_mut()
                    .ok_or("expected tempo, end, clip, note or track declaration")?;
                match words {
                    ["patch", fields @ ..] if !fields.is_empty() => {
                        let base = t.base.as_mut().ok_or("drum kit has no melodic patch")?;
                        for (key, raw) in options(fields)? {
                            if !t.edits.insert(key.to_owned()) {
                                return Err(format!("duplicate patch parameter '{key}'"));
                            }
                            let value = raw
                                .parse::<f32>()
                                .map_err(|_| format!("invalid {key} '{raw}'"))?;
                            crate::synth::design::edit_patch(base, key, value)?;
                        }
                    }
                    ["play", name, at, fields @ ..] => {
                        let clip = self
                            .clips
                            .get(name)
                            .ok_or_else(|| format!("unknown clip '{name}'"))?;
                        play(t, clip, beat(at)?, fields, line, &mut self.budget)?;
                    }
                    [kind @ ("curve" | "step"), name, points @ ..] => {
                        automation(t, name, points, *kind == "curve", line)?
                    }
                    _ => {
                        return Err(format!(
                            "unexpected '{}' or invalid arguments in track '{}'",
                            words[0], t.id
                        ))
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn parse(source: &str) -> Result<Performance, ScoreError> {
    let mut parser = Parser {
        version: false,
        clips: BTreeMap::new(),
        current_clip: None,
        project: Performance::default(),
        budget: MAX_NOTES,
    };
    if source.len() > 4 * 1024 * 1024 {
        return Err(super::error(1, "session exceeds 4 MiB"));
    }
    for (i, line) in source.lines().enumerate() {
        let words: Vec<_> = line
            .split_whitespace()
            .take_while(|w| !w.starts_with('#'))
            .collect();
        if !words.is_empty() {
            parser
                .line(&words, i + 1)
                .map_err(|message| super::error(i + 1, message))?;
        }
    }
    if parser.project.tracks.is_empty() {
        return Err(super::error(1, "session requires at least one track"));
    }
    Ok(parser.project)
}
