//! Editable performance sessions (.shp). Keep musical positions in beats until
//! composition is complete; all tracks share one tempo map and one sequencer.
//! See docs/agent.md for syntax. No authoring code runs in the audio callback.

mod json;
mod parse;
mod time;

use crate::{MidiEvent, MidiSequencer, MidiSong, PresetMetadata, ScoreError, TimedEvent};
pub use json::{patch_json, preset_json, quote};
pub use parse::{is_session, preset};
use std::collections::{BTreeMap, BTreeSet};
use time::TempoMap;

#[derive(Debug, Clone)]
pub struct TrackInfo {
    pub id: String,
    pub channel: u8,
    pub instrument: Option<PresetMetadata>,
    pub notes: usize,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub song: MidiSong,
    pub patches: [Option<PresetMetadata>; 16],
    pub tracks: Vec<TrackInfo>,
}

impl Session {
    /// Isolate a track, preserving the entire timeline including trailing rests.
    pub fn solo(&mut self, id: &str) -> Result<(), String> {
        let ch = self
            .tracks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("unknown track '{id}'"))?
            .channel;
        self.song.events.retain(|e| channel(&e.event) == ch);
        self.song.track_names.retain(|s| s == id);
        self.tracks.retain(|t| t.channel == ch);
        for (i, p) in self.patches.iter_mut().enumerate() {
            if i != ch as usize {
                *p = None;
            }
        }
        Ok(())
    }

    /// Install each returned Some(patch) with SoundHallEngine::set_patch before
    /// sequencing. A session has only initial bank/program events; remove those
    /// for custom voices so they won't reset the override on the very first frame.
    pub fn into_playback(mut self) -> (MidiSong, [Option<PresetMetadata>; 16]) {
        self.song.events.retain(|e| {
            !matches!(
                e.event,
                MidiEvent::ControlChange { cc: 0, .. } | MidiEvent::ProgramChange { .. }
            ) || self.patches[channel(&e.event) as usize].is_none()
        });
        (self.song, self.patches)
    }
}

fn channel(event: &MidiEvent) -> u8 {
    match *event {
        MidiEvent::NoteOn { channel, .. }
        | MidiEvent::NoteOff { channel, .. }
        | MidiEvent::ProgramChange { channel, .. }
        | MidiEvent::ControlChange { channel, .. }
        | MidiEvent::PitchBend { channel, .. }
        | MidiEvent::AllNotesOff { channel }
        | MidiEvent::AllSoundOff { channel } => channel,
    }
}

#[derive(Default)]
struct Performance {
    tempo: TempoMap,
    tracks: Vec<Track>,
    end: Option<f64>,
}

struct Note {
    line: usize,
    at: f64,
    duration: f64,
    key: u8,
    velocity: u8,
}

struct Clip {
    length: f64,
    notes: Vec<Note>,
}

struct Lane {
    line: usize,
    linear: bool,
    knots: Vec<(f64, f64)>,
}

#[derive(Default)]
struct Track {
    id: String,
    channel: u8,
    base: Option<PresetMetadata>,
    edits: BTreeSet<String>,
    mix: Vec<(u8, u8)>,
    bend_range: Option<u8>,
    notes: Vec<Note>,
    lanes: BTreeMap<u8, Lane>,
    end: f64,
}

fn error(line: usize, message: impl Into<String>) -> ScoreError {
    ScoreError {
        line,
        message: message.into(),
    }
}

fn cc(channel: u8, cc: u8, value: u8) -> MidiEvent {
    MidiEvent::ControlChange { channel, cc, value }
}

struct Timeline {
    tempo: TempoMap,
    events: Vec<TimedEvent>,
    end: f64,
    // Cap work before expansion, including curves that quantize to repeated values.
    automation_budget: usize,
}

impl Timeline {
    fn at(&mut self, beat: f64, event: MidiEvent) {
        // Canonicalise floating point roundoff at touching clip boundaries.
        let time_sec = (self.tempo.seconds(beat) * 1e9).round() * 1e-9;
        self.events.push(TimedEvent { time_sec, event });
    }

    fn lane(&mut self, channel: u8, controller: u8, lane: &Lane) -> Result<(), ScoreError> {
        let mut prev = None;
        let mut last_value = None;
        for &(beat, value) in &lane.knots {
            let (b0, v0) = prev.unwrap_or((beat, value));
            let start = self.tempo.seconds(b0);
            let elapsed = self.tempo.seconds(beat) - start;
            let steps = if lane.linear && v0 != value {
                // Sample ramps every <=4 ms in real time, interpolating in beats.
                (elapsed * 250.0).ceil().max(1.0) as usize
            } else {
                1
            };
            self.automation_budget = self
                .automation_budget
                .checked_sub(steps)
                .ok_or_else(|| error(lane.line, "automation exceeds 2 million control points"))?;
            for i in 1..=steps {
                let at = if i == steps {
                    beat
                } else {
                    self.tempo
                        .beat(start + elapsed * i as f64 / steps as f64)
                        .clamp(b0, beat)
                };
                let fraction = if i == steps {
                    1.0
                } else {
                    (at - b0) / (beat - b0)
                };
                let v = (v0 + (value - v0) * fraction).round().min(16383.0) as u16;
                if last_value == Some(v) {
                    continue;
                }
                last_value = Some(v);
                let event = if controller == parse::BEND {
                    MidiEvent::PitchBend {
                        channel,
                        value_14bit: v,
                    }
                } else {
                    cc(channel, controller, v as u8)
                };
                self.at(at, event);
            }
            prev = Some((beat, value));
            self.end = self.end.max(beat);
        }
        Ok(())
    }

    fn add(&mut self, t: &mut Track) -> Result<(), ScoreError> {
        let channel = t.channel;
        if let Some(lane) = t.lanes.get(&74) {
            let supported = t.base.is_some_and(|p| match p.patch {
                crate::SynthEngineKind::FormantSubtractive(_)
                | crate::SynthEngineKind::BowedString(_)
                | crate::SynthEngineKind::WindBore(_) => true,
                crate::SynthEngineKind::Fm4Op(fm) => {
                    fm.algorithm != crate::synth::patch::FmAlgorithm::Parallel
                }
                _ => false,
            });
            if !supported {
                return Err(error(
                    lane.line,
                    "timbre requires bowed strings, winds, subtractive synthesis or an FM algorithm with modulation",
                ));
            }
        }
        if let Some(p) = t.base {
            self.at(0.0, cc(channel, 0, p.bank));
            self.at(
                0.0,
                MidiEvent::ProgramChange {
                    channel,
                    program: p.program,
                },
            );
        }
        if let Some(range) = t.bend_range {
            for (num, v) in [(101, 0), (100, 0), (6, range), (101, 127), (100, 127)] {
                self.at(0.0, cc(channel, num, v));
            }
        }
        for &(num, v) in &t.mix {
            self.at(0.0, cc(channel, num, v));
        }
        for (&control, lane) in &t.lanes {
            self.lane(channel, control, lane)?;
        }
        t.notes.sort_by(|a, b| a.at.total_cmp(&b.at));
        let mut off = [0.0; 128];
        self.end = self.end.max(t.end);
        for n in &t.notes {
            let note = n.key;
            let until = n.at + n.duration;
            if channel == 9 && !(35..=81).contains(&note) {
                return Err(error(n.line, format!("drum {note} not in kit (35..81)")));
            }
            if channel != 9 && off[note as usize] > n.at + 1e-9 {
                return Err(error(n.line,format!("overlapping MIDI key {note} in '{}' at beat {} (use another channel for unison)",t.id,n.at)));
            }
            if self.tempo.seconds(until) > MidiSequencer::MAX_RENDER_SECONDS {
                return Err(error(n.line, "note exceeds 30-minute timeline"));
            }
            self.at(
                n.at,
                MidiEvent::NoteOn {
                    channel,
                    note,
                    velocity: n.velocity,
                },
            );
            if channel != 9 {
                self.at(until, MidiEvent::NoteOff { channel, note });
                off[note as usize] = until;
            }
            self.end = self.end.max(until);
        }
        Ok(())
    }
}

/// Parse and validate the entire score without instantiating the synthesizer.
pub fn parse_session(source: &str) -> Result<Session, ScoreError> {
    let p = parse::parse(source)?;
    let mut timeline = Timeline {
        tempo: p.tempo,
        events: Vec::new(),
        end: p.end.unwrap_or_default(),
        automation_budget: 2_000_000,
    };
    let mut patches = [None; 16];
    let mut tracks = vec![];
    for mut t in p.tracks {
        timeline.add(&mut t)?;
        if !t.edits.is_empty() {
            patches[t.channel as usize] = t.base;
        }
        tracks.push(TrackInfo {
            id: t.id,
            channel: t.channel,
            instrument: t.base,
            notes: t.notes.len(),
        });
    }
    let seconds = timeline.tempo.seconds(timeline.end);
    if seconds > MidiSequencer::MAX_RENDER_SECONDS {
        return Err(error(1, "session exceeds 30-minute timeline"));
    }
    let names = tracks.iter().map(|t| t.id.clone()).collect();
    let mut song = MidiSong::new(timeline.events, names);
    song.duration_secs = seconds;
    Ok(Session {
        song,
        tracks,
        patches,
    })
}
