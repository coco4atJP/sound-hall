//! Deterministic, render-time humanization layer between a score and the synth engine.
//!
//! A [`MidiSong`] is only a list of time-stamped events, so scores rendered straight from
//! it sound mechanical: every note of a chord starts on the same frame, repeated notes
//! have identical strength and length, and expression never moves. `humanize_song`
//! returns a *new* song with a small amount of performance variation while leaving the
//! source score untouched, so "dry" and "humanized" renders can be A/B compared.
//!
//! Everything is driven by a tiny self-contained SplitMix64 PRNG seeded from
//! [`HumanizeConfig::seed`] (zero external dependencies). The same seed and input always
//! produce the same output, and `amount == 0.0` returns an exact copy of the input events.
//!
//! # Approximations
//!
//! [`MidiSong`] carries no tempo map, so the layer cannot know the true beat or bar
//! position of a note. It instead uses a nominal 120 BPM grid (0.5 s per beat, 2.0 s per
//! assumed 4/4 bar) derived purely from `time_sec`. That grid is used only as a *weight*:
//! notes near beat boundaries get slightly less timing jitter and a tiny metric accent,
//! while notes near the half-beat (offbeats) get the larger end of the jitter range.
//! It never moves notes onto the grid.
//!
//! Drums (GM channel 10 / index 9) define the groove, so they receive no chord roll, no
//! note-length change, and only a shared sub-millisecond jitter per near-simultaneous hit
//! cluster (so a kick and hat played together stay aligned). Velocity still varies subtly.

use std::collections::BTreeMap;

use super::event::{MidiEvent, MidiSong, TimedEvent};

/// Default humanization amount when `--humanize` is given without an explicit value.
pub const DEFAULT_HUMANIZE_AMOUNT: f32 = 0.5;
/// Default deterministic PRNG seed.
pub const DEFAULT_HUMANIZE_SEED: u64 = 0x5EED_5EED;

/// Configuration for [`humanize_song`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HumanizeConfig {
    /// Seed for the deterministic SplitMix64 PRNG.
    pub seed: u64,
    /// Strength of the humanization in `0.0..=1.0`. `0.0` disables it entirely (identity).
    pub amount: f32,
}

impl Default for HumanizeConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_HUMANIZE_SEED,
            amount: DEFAULT_HUMANIZE_AMOUNT,
        }
    }
}

// --- Timing constants -------------------------------------------------------------

/// Nominal beat length for the tempo-map-less approximation (120 BPM).
const NOMINAL_BEAT_SEC: f64 = 0.5;
/// Nominal 4/4 bar length at 120 BPM.
const NOMINAL_BAR_SEC: f64 = 2.0;
/// Half-width of the smooth window around a nominal bar downbeat used for accenting.
const NOMINAL_DOWNBEAT_WINDOW_SEC: f64 = 0.08;
/// Maximum timing jitter on a beat (seconds, at `amount = 1`).
const ONBEAT_JITTER_SEC: f64 = 0.008;
/// Maximum timing jitter on an offbeat (seconds, at `amount = 1`).
const OFFBEAT_JITTER_SEC: f64 = 0.020;
/// Maximum shared timing jitter for drum hits (seconds, at `amount = 1`).
const DRUM_JITTER_SEC: f64 = 0.001;

/// Notes on the same channel starting within this window are treated as one chord.
const CHORD_TOLERANCE_SEC: f64 = 0.008;
/// Roll offset added per chord voice (seconds, at `amount = 1`).
const CHORD_ROLL_STEP_SEC: f64 = 0.008;
/// Hard cap on chord roll spread (seconds, at `amount = 1`).
const CHORD_ROLL_MAX_SPREAD_SEC: f64 = 0.030;

// --- Velocity / note-length constants ---------------------------------------------

/// Relative velocity variation range (`±10%` at `amount = 1`).
const VELOCITY_VARIATION: f64 = 0.10;
/// Subtle accent added near a nominal bar downbeat (`+3%` at `amount = 1`).
const DOWNBEAT_ACCENT: f64 = 0.03;
/// Duration factor range at `amount = 1`.
const LENGTH_FACTOR_MIN: f64 = 0.92;
const LENGTH_FACTOR_MAX: f64 = 1.05;
/// Minimum supported length floor, without extending originally shorter notes.
const MIN_NOTE_LEN_SEC: f64 = 0.030;

// --- Phrase / CC11 constants ------------------------------------------------------

/// A rest longer than this splits a channel's notes into separate phrases (seconds).
const PHRASE_GAP_SEC: f64 = 0.8;
/// Expression arc depth at `amount = 1`: phrase edges sit at ~0.85, middle at 1.0.
const PHRASE_EXPR_DEPTH: f64 = 0.15;
/// Approximate spacing of inserted CC11 events (one per ~150 ms during phrases).
const CC_STEP_SEC: f64 = 0.15;
/// Additional interior samples beyond phrase boundaries, per MIDI channel per song.
const MAX_INTERIOR_CC_PER_CHANNEL: usize = 8192;

/// SplitMix64: tiny, fast, self-contained deterministic PRNG (no dependencies).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)` with 53 bits of precision.
    fn next_unit_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    /// Uniform in `[-1, 1)`.
    fn next_signed_f64(&mut self) -> f64 {
        self.next_unit_f64() * 2.0 - 1.0
    }
}

/// Position within the nominal beat grid, mapped to `0` on-beat and `1` at the half-beat.
fn offbeat_weight(time_sec: f64) -> f64 {
    if !time_sec.is_finite() {
        return 0.0;
    }
    let phase = (time_sec / NOMINAL_BEAT_SEC).rem_euclid(1.0);
    let dist_from_beat = phase.min(1.0 - phase);
    (dist_from_beat / 0.5).clamp(0.0, 1.0)
}

/// Triangular `0..=1` weight for notes close to the nominal 4/4 bar downbeat.
fn downbeat_weight(time_sec: f64) -> f64 {
    if !time_sec.is_finite() {
        return 0.0;
    }
    let pos = time_sec.rem_euclid(NOMINAL_BAR_SEC);
    let dist = pos.min(NOMINAL_BAR_SEC - pos);
    (1.0 - dist / NOMINAL_DOWNBEAT_WINDOW_SEC).clamp(0.0, 1.0)
}

/// Per-note working state while pairing and transforming note events.
#[derive(Clone, Copy, Debug)]
struct NoteSpan {
    on_idx: usize,
    off_idx: Option<usize>,
    channel: u8,
    note: u8,
    velocity: u8,
    start: f64,
    end: Option<f64>,
    new_velocity: u8,
    new_on: f64,
    new_off: Option<f64>,
}

/// Returns a humanized copy of `song` without mutating the input.
///
/// Transformations, all scaled by `config.amount`:
/// - **Timing**: paired note-on/note-off events move together by a few ms (up to ±8 ms
///   on nominal beats and ±20 ms on offbeats at `amount = 1`, clamped to `>= 0`).
/// - **Chord roll**: notes on the same channel starting within ~8 ms are treated as a
///   chord, share one timing displacement, and are staggered low-to-high by up to 30 ms.
/// - **Velocity**: ±10% variation plus a subtle `+3%` accent near nominal bar downbeats,
///   clamped to `1..=127`.
/// - **Note length**: paired note durations vary by `0.92x..=1.05x`, preserving short articulations,
///   never crossing the next same-pitch note-on on the same channel.
/// - **Phrase CC11**: each channel without existing CC11 gets a gentle `0.85 -> 1.0 ->
///   0.85` expression arc per phrase (phrases split at rests > 0.8 s), sampled about
///   every 150 ms, and reset to `127` at the end of every phrase. Channels that already
///   contain CC11 events are skipped so the layer does not fight authored expression.
///
/// Drums (channel 9) skip roll and length variation and get at most ±1 ms shared jitter.
pub fn humanize_song(song: &MidiSong, config: &HumanizeConfig) -> MidiSong {
    let amount = if config.amount.is_finite() {
        config.amount.clamp(0.0, 1.0)
    } else {
        0.0
    } as f64;

    // amount == 0 must be truly off: exact event identity, no sorting/reconstruction.
    if amount <= 0.0 {
        return song.clone();
    }

    if song
        .events
        .iter()
        .any(|e| !e.time_sec.is_finite() || e.time_sec < 0.0)
    {
        return song.clone();
    }
    let n = song.events.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        song.events[a]
            .time_sec
            .total_cmp(&song.events[b].time_sec)
            .then(a.cmp(&b))
    });

    // Pair each NoteOff with the oldest sounding NoteOn of the same channel+pitch (FIFO).
    let mut pending: BTreeMap<(u8, u8), std::collections::VecDeque<usize>> = BTreeMap::new();
    let mut spans: Vec<NoteSpan> = Vec::new();
    let mut on_to_span: Vec<Option<usize>> = vec![None; n];
    let mut off_to_span: Vec<Option<usize>> = vec![None; n];

    for idx in order {
        match &song.events[idx].event {
            MidiEvent::NoteOn {
                channel,
                note,
                velocity,
            } if *velocity > 0 => {
                let span_idx = spans.len();
                spans.push(NoteSpan {
                    on_idx: idx,
                    off_idx: None,
                    channel: *channel,
                    note: *note,
                    velocity: *velocity,
                    start: song.events[idx].time_sec,
                    end: None,
                    new_velocity: *velocity,
                    new_on: song.events[idx].time_sec,
                    new_off: None,
                });
                on_to_span[idx] = Some(span_idx);
                pending
                    .entry((*channel & 0x0f, *note & 0x7f))
                    .or_default()
                    .push_back(span_idx);
            }
            MidiEvent::NoteOff { channel, note }
            | MidiEvent::NoteOn {
                channel,
                note,
                velocity: 0,
            } => {
                if let Some(queue) = pending.get_mut(&(*channel & 0x0f, *note & 0x7f)) {
                    if let Some(span_idx) = queue.pop_front() {
                        spans[span_idx].off_idx = Some(idx);
                        spans[span_idx].end = Some(song.events[idx].time_sec);
                        off_to_span[idx] = Some(span_idx);
                    }
                }
            }
            _ => {}
        }
    }

    let mut rng = SplitMix64::new(config.seed);

    // --- Timing jitter + chord roll ------------------------------------------------
    // Cluster notes per channel by start time so a chord shares one timing displacement
    // and is rolled low-to-high; drums share a tiny displacement but are never rolled.
    let mut new_ons = vec![0.0_f64; spans.len()];
    let mut by_channel: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
    for (si, sp) in spans.iter().enumerate() {
        by_channel.entry(sp.channel & 0x0F).or_default().push(si);
    }

    for (ch, mut idxs) in by_channel {
        idxs.sort_by(|&a, &b| {
            spans[a]
                .start
                .total_cmp(&spans[b].start)
                .then(spans[a].on_idx.cmp(&spans[b].on_idx))
        });
        let mut i = 0;
        while i < idxs.len() {
            let anchor = spans[idxs[i]].start;
            let mut j = i + 1;
            while j < idxs.len() && spans[idxs[j]].start - anchor <= CHORD_TOLERANCE_SEC {
                j += 1;
            }
            let cluster = &idxs[i..j];
            let cluster_time = anchor;
            let sign = rng.next_signed_f64();

            let shared_shift = if ch == 9 {
                // Drums define the groove: keep simultaneous kick/hat aligned and only
                // allow a sub-millisecond timing deviation.
                sign * DRUM_JITTER_SEC * amount
            } else {
                let weight = offbeat_weight(cluster_time);
                let max_jitter = (ONBEAT_JITTER_SEC
                    + (OFFBEAT_JITTER_SEC - ONBEAT_JITTER_SEC) * weight)
                    * amount;
                sign * max_jitter
            };

            if ch == 9 || cluster.len() == 1 {
                for &si in cluster {
                    new_ons[si] = (spans[si].start + shared_shift.max(-cluster_time)).max(0.0);
                }
            } else {
                // Chord roll: lowest note first, spread capped at ~30 ms.
                let mut by_pitch: Vec<usize> = cluster.to_vec();
                by_pitch.sort_by(|&a, &b| {
                    spans[a]
                        .note
                        .cmp(&spans[b].note)
                        .then(spans[a].on_idx.cmp(&spans[b].on_idx))
                });
                let total_spread = (CHORD_ROLL_STEP_SEC * (by_pitch.len() - 1) as f64)
                    .min(CHORD_ROLL_MAX_SPREAD_SEC)
                    * amount;
                let denom = (by_pitch.len() - 1) as f64;
                for (rank, &si) in by_pitch.iter().enumerate() {
                    let roll = total_spread * (rank as f64 / denom);
                    new_ons[si] = (cluster_time + shared_shift + roll).max(0.0);
                }
            }
            i = j;
        }
    }
    for (sp, &onset) in spans.iter_mut().zip(new_ons.iter()) {
        sp.new_on = onset;
    }

    // --- Velocity variation --------------------------------------------------------
    // Independent per note so repeated notes are not identical; drums still get this,
    // just not timing rolls.
    for sp in spans.iter_mut() {
        let variation = rng.next_signed_f64() * VELOCITY_VARIATION;
        let accent = downbeat_weight(sp.start) * DOWNBEAT_ACCENT;
        let mult = 1.0 + amount * (variation + accent);
        let vel = (sp.velocity as f64 * mult).round();
        sp.new_velocity = vel.clamp(1.0, 127.0) as u8;
    }

    // Preserve timings for dense or overlapping same-pitch runs. The synth's NoteOff
    // releases all voices at that pitch; a reordered retrigger is not interchangeable.
    let mut by_pitch: BTreeMap<(u8, u8), Vec<usize>> = BTreeMap::new();
    for (si, sp) in spans.iter().enumerate() {
        by_pitch
            .entry((sp.channel & 15, sp.note & 127))
            .or_default()
            .push(si);
    }
    let mut keep = vec![false; spans.len()];
    for idxs in by_pitch.values() {
        if idxs.iter().any(|&i| spans[i].end.is_none())
            || idxs.windows(2).any(|p| {
                let (a, b) = (spans[p[0]], spans[p[1]]);
                a.end.unwrap_or(a.start) + 0.100 >= b.start
            })
        {
            for &i in idxs {
                keep[i] = true;
            }
        }
    }

    // Treat MIDI controller/patch events and unmatched releases as fixed boundaries.
    let mut boundaries = [const { Vec::<f64>::new() }; 16];
    for (idx, te) in song.events.iter().enumerate() {
        if on_to_span[idx].is_some() || off_to_span[idx].is_some() {
            continue;
        }
        let ch = match te.event {
            MidiEvent::NoteOn { channel, .. }
            | MidiEvent::NoteOff { channel, .. }
            | MidiEvent::ProgramChange { channel, .. }
            | MidiEvent::ControlChange { channel, .. }
            | MidiEvent::PitchBend { channel, .. }
            | MidiEvent::AllNotesOff { channel }
            | MidiEvent::AllSoundOff { channel } => channel,
        };
        boundaries[(ch & 15) as usize].push(te.time_sec);
    }
    for times in &mut boundaries {
        times.sort_by(f64::total_cmp);
    }
    for (si, sp) in spans.iter_mut().enumerate() {
        let times = &boundaries[(sp.channel & 15) as usize];
        let crosses = |from: f64, to: f64| {
            from != to
                && times
                    .get(times.partition_point(|&t| t < from.min(to)))
                    .is_some_and(|&t| t <= from.max(to))
        };
        let mut end = sp.end;
        if let Some(original_end) = sp.end {
            let orig_dur = (original_end - sp.start).max(0.0);
            let dur = if (sp.channel & 15) == 9 {
                orig_dur
            } else {
                let raw_factor = LENGTH_FACTOR_MIN
                    + (LENGTH_FACTOR_MAX - LENGTH_FACTOR_MIN) * rng.next_unit_f64();
                // Approach exact identity continuously as amount approaches zero.
                let target = (orig_dur * raw_factor).max(orig_dur.min(MIN_NOTE_LEN_SEC));
                orig_dur + amount * (target - orig_dur)
            };
            end = Some(sp.new_on + dur);
        }
        if keep[si]
            || crosses(sp.start, sp.new_on)
            || sp.end.zip(end).is_some_and(|(from, to)| crosses(from, to))
        {
            sp.new_on = sp.start;
            end = sp.end;
        }
        sp.new_off = end;
    }

    for idxs in by_pitch.values() {
        if idxs.windows(2).any(|p| {
            let (a, b) = (spans[p[0]], spans[p[1]]);
            a.end.is_some_and(|end| end < b.start) && a.new_off.is_some_and(|end| end >= b.new_on)
        }) {
            for &i in idxs {
                spans[i].new_on = spans[i].start;
                spans[i].new_off = spans[i].end;
            }
        }
    }

    // --- Phrase-level CC11 expression ---------------------------------------------
    // Build note intervals per channel in transformed time, split into phrases at rests > 0.8 s,
    // and draw a slow crescendo/decrescendo arc. A channel with authored CC11 is skipped
    // entirely so we never fight existing expression automation.
    let mut intervals_by_channel: BTreeMap<u8, Vec<(f64, f64)>> = BTreeMap::new();
    for sp in &spans {
        let ch = sp.channel & 0x0F;
        let end = sp.new_off.unwrap_or(sp.new_on).max(sp.new_on);
        intervals_by_channel
            .entry(ch)
            .or_default()
            .push((sp.new_on, end));
    }

    let mut has_input_cc11 = [false; 16];
    for te in &song.events {
        if let MidiEvent::ControlChange {
            channel, cc: 11, ..
        } = te.event
        {
            has_input_cc11[(channel & 0x0F) as usize] = true;
        }
    }

    // (time_sec, channel, value)
    let mut inserted_cc11: Vec<(f64, u8, u8)> = Vec::new();
    for (ch, mut intervals) in intervals_by_channel {
        if has_input_cc11[ch as usize] {
            continue;
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));

        let mut phrases: Vec<(f64, f64)> = Vec::new();
        for (start, end) in intervals {
            if !start.is_finite() || !end.is_finite() {
                continue;
            }
            if let Some(last) = phrases.last_mut() {
                if start - last.1 <= PHRASE_GAP_SEC {
                    if end > last.1 {
                        last.1 = end;
                    }
                    continue;
                }
            }
            phrases.push((start, end));
        }

        let mut interior_remaining = MAX_INTERIOR_CC_PER_CHANNEL;
        for (phrase_start, phrase_end) in phrases {
            let phrase_end = phrase_end.max(phrase_start);
            let dur = phrase_end - phrase_start;
            let depth = PHRASE_EXPR_DEPTH * amount;
            let steps = ((dur / CC_STEP_SEC).ceil() as usize)
                .saturating_sub(1)
                .min(interior_remaining);
            interior_remaining -= steps;
            let spacing = CC_STEP_SEC.max(dur / (steps + 1) as f64);
            let sample_times = std::iter::once(phrase_start)
                .chain((1..=steps).map(|k| phrase_start + k as f64 * spacing));

            for t in sample_times {
                let u = if dur > 1e-9 {
                    ((t - phrase_start) / dur).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let arc = (std::f64::consts::PI * u).sin();
                // Edges sit at 1 - depth (~0.85 at amount 1), the middle rises to 1.0.
                let norm = 1.0 - depth * (1.0 - arc);
                let value = (norm * 127.0).round().clamp(0.0, 127.0) as u8;
                inserted_cc11.push((t, ch, value));
            }
            // Reset to full expression at the phrase end so nothing leaks into later bars.
            inserted_cc11.push((phrase_end, ch, 127));
        }
    }

    // --- Assemble and sort ---------------------------------------------------------
    // Inserted expression goes first; original events keep their supplied tie order.
    let mut staged: Vec<(f64, u8, usize, MidiEvent)> =
        Vec::with_capacity(song.events.len() + inserted_cc11.len());
    for (idx, te) in song.events.iter().enumerate() {
        if let Some(si) = on_to_span[idx] {
            let sp = &spans[si];
            staged.push((
                sp.new_on,
                1,
                idx,
                MidiEvent::NoteOn {
                    channel: sp.channel,
                    note: sp.note,
                    velocity: sp.new_velocity,
                },
            ));
        } else if let Some(si) = off_to_span[idx] {
            let sp = &spans[si];
            let time = sp.new_off.unwrap_or(te.time_sec);
            staged.push((time, 1, idx, te.event.clone()));
        } else {
            staged.push((te.time_sec, 1, idx, te.event.clone()));
        }
    }
    let base_order = song.events.len();
    for (k, &(time, channel, value)) in inserted_cc11.iter().enumerate() {
        staged.push((
            time,
            0,
            base_order + k,
            MidiEvent::ControlChange {
                channel,
                cc: 11,
                value,
            },
        ));
    }
    staged.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

    let events: Vec<TimedEvent> = staged
        .into_iter()
        .map(|(time_sec, _, _, event)| TimedEvent { time_sec, event })
        .collect();
    let last_time = events
        .last()
        .map(|e| {
            if e.time_sec.is_finite() {
                e.time_sec.max(0.0)
            } else {
                0.0
            }
        })
        .unwrap_or(0.0);
    let duration_secs = if song.duration_secs.is_finite() {
        song.duration_secs.max(last_time)
    } else {
        last_time
    };

    MidiSong {
        events,
        duration_secs,
        track_names: song.track_names.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn on(channel: u8, note: u8, velocity: u8, time_sec: f64) -> TimedEvent {
        TimedEvent {
            time_sec,
            event: MidiEvent::NoteOn {
                channel,
                note,
                velocity,
            },
        }
    }

    fn off(channel: u8, note: u8, time_sec: f64) -> TimedEvent {
        TimedEvent {
            time_sec,
            event: MidiEvent::NoteOff { channel, note },
        }
    }

    fn cc(channel: u8, cc: u8, value: u8, time_sec: f64) -> TimedEvent {
        TimedEvent {
            time_sec,
            event: MidiEvent::ControlChange { channel, cc, value },
        }
    }

    fn make_song(events: Vec<TimedEvent>) -> MidiSong {
        MidiSong::new(events, vec!["Test".to_string()])
    }

    fn note_ons(song: &MidiSong, channel: u8) -> Vec<(u8, u8, f64)> {
        song.events
            .iter()
            .filter_map(|te| match te.event {
                MidiEvent::NoteOn {
                    channel: c,
                    note,
                    velocity,
                } if c == channel => Some((note, velocity, te.time_sec)),
                _ => None,
            })
            .collect()
    }

    fn note_offs(song: &MidiSong, channel: u8) -> Vec<(u8, f64)> {
        song.events
            .iter()
            .filter_map(|te| match te.event {
                MidiEvent::NoteOff { channel: c, note } if c == channel => {
                    Some((note, te.time_sec))
                }
                _ => None,
            })
            .collect()
    }

    fn cc11_events(song: &MidiSong, channel: u8) -> Vec<(f64, u8)> {
        song.events
            .iter()
            .filter_map(|te| match te.event {
                MidiEvent::ControlChange {
                    channel: c,
                    cc: 11,
                    value,
                } if c == channel => Some((te.time_sec, value)),
                _ => None,
            })
            .collect()
    }

    fn simple_melody() -> MidiSong {
        // Single-voice melody with mixed on/off beats and steady durations.
        let mut events = Vec::new();
        for i in 0..16 {
            let t = i as f64 * 0.25;
            let note = 60 + (i % 5) as u8;
            events.push(on(0, note, 90, t));
            events.push(off(0, note, t + 0.22));
        }
        make_song(events)
    }

    #[test]
    fn amount_zero_is_exact_identity() {
        let song = make_song(vec![
            cc(0, 7, 100, 0.0),
            on(0, 60, 90, 0.0),
            on(0, 64, 88, 0.0),
            cc(1, 11, 80, 0.0),
            on(1, 67, 85, 0.1),
            off(1, 67, 0.5),
            off(0, 60, 0.5),
            off(0, 64, 0.5),
            on(9, 36, 100, 0.0),
            on(9, 42, 80, 0.25),
        ]);
        let snapshot = song.clone();
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 12345,
                amount: 0.0,
            },
        );
        assert_eq!(out.events, song.events);
        assert_eq!(out.duration_secs, song.duration_secs);
        assert_eq!(out.track_names, song.track_names);
        // Input untouched.
        assert_eq!(song.events, snapshot.events);

        let out2 = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 999,
                amount: 0.0,
            },
        );
        assert_eq!(out.events, out2.events);
    }

    #[test]
    fn deterministic_same_seed() {
        let mut events = vec![cc(1, 11, 70, 0.0)];
        for i in 0..12 {
            let t = i as f64 * 0.3;
            events.push(on(0, 60 + (i % 4) as u8, 84 + (i % 3) as u8, t));
            events.push(off(0, 60 + (i % 4) as u8, t + 0.25));
            events.push(on(1, 48 + (i % 3) as u8, 90, t));
            events.push(off(1, 48 + (i % 3) as u8, t + 0.2));
        }
        // A chord and some drums too.
        events.extend([
            on(2, 60, 80, 1.0),
            on(2, 64, 82, 1.0),
            on(2, 67, 84, 1.0),
            off(2, 60, 1.5),
            off(2, 64, 1.5),
            off(2, 67, 1.5),
            on(9, 36, 100, 0.5),
            on(9, 42, 80, 0.5),
            on(9, 38, 95, 1.0),
        ]);
        let song = make_song(events);
        let snapshot = song.clone();
        let cfg = HumanizeConfig {
            seed: 42,
            amount: 0.8,
        };
        let a = humanize_song(&song, &cfg);
        let b = humanize_song(&song, &cfg);
        assert_eq!(a.events, b.events);
        assert_eq!(a.duration_secs, b.duration_secs);
        assert_eq!(a.track_names, b.track_names);
        assert_eq!(song.events, snapshot.events);

        let c = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 43,
                amount: 0.8,
            },
        );
        assert_ne!(a.events, c.events);
    }

    #[test]
    fn jitter_stays_non_negative_and_within_bounds() {
        let song = simple_melody();
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 7,
                amount: 1.0,
            },
        );
        let orig = note_ons(&song, 0);
        let transformed = note_ons(&out, 0);
        assert_eq!(orig.len(), transformed.len());
        for (&(orig_note, _, orig_t), &(note, _, t)) in orig.iter().zip(transformed.iter()) {
            assert_eq!(orig_note, note);
            assert!(t >= 0.0, "negative onset {t}");
            assert!(
                (t - orig_t).abs() <= OFFBEAT_JITTER_SEC + 1e-9,
                "jitter {} exceeded cap",
                t - orig_t
            );
        }
        // Pair each NoteOff with the preceding NoteOn and check ordering.
        let ons = note_ons(&out, 0);
        let offs = note_offs(&out, 0);
        assert_eq!(ons.len(), offs.len());
        for (&(on_note, _, on_t), &(off_note, off_t)) in ons.iter().zip(offs.iter()) {
            assert_eq!(on_note, off_note);
            assert!(off_t > on_t, "NoteOff must stay after NoteOn");
            assert!(on_t >= 0.0);
        }
        // Events overall are non-negative, finite, and non-decreasing in time.
        for te in &out.events {
            assert!(te.time_sec >= 0.0);
            assert!(te.time_sec.is_finite());
        }
        for pair in out.events.windows(2) {
            assert!(pair[0].time_sec <= pair[1].time_sec);
        }
    }

    #[test]
    fn velocity_stays_in_range_and_varies() {
        let mut events = Vec::new();
        // mid velocities at various times, plus clamped extremes
        for i in 0..24 {
            let t = i as f64 * 0.37;
            events.push(on(0, 60, 64, t));
            events.push(off(0, 60, t + 0.2));
        }
        events.push(on(1, 61, 127, 0.1));
        events.push(off(1, 61, 0.3));
        events.push(on(1, 62, 1, 0.6));
        events.push(off(1, 62, 0.8));
        let song = make_song(events);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 99,
                amount: 1.0,
            },
        );
        let orig = note_ons(&song, 0);
        let transformed = note_ons(&out, 0);
        let mut any_changed = false;
        for (&(_, orig_v, _), &(_, new_v, _)) in orig.iter().zip(transformed.iter()) {
            assert!((1..=127).contains(&new_v));
            let expected_min = (orig_v as f64 * (1.0 - VELOCITY_VARIATION)).floor() as i32;
            let expected_max =
                (orig_v as f64 * (1.0 + VELOCITY_VARIATION + DOWNBEAT_ACCENT)).ceil() as i32;
            let v = new_v as i32;
            assert!(
                v >= expected_min - 1 && v <= expected_max + 1,
                "velocity {new_v} out of expected range for {orig_v}"
            );
            if new_v != orig_v {
                any_changed = true;
            }
        }
        assert!(any_changed, "velocity should not be identical everywhere");
        for &(_, v, _) in &note_ons(&out, 1) {
            assert!((1..=127).contains(&v));
        }
    }

    #[test]
    fn pairing_and_order_preserved_with_tight_retriggers() {
        let mut events = Vec::new();
        // Repeated same pitch only 50 ms apart, with short 40 ms notes: length variation
        // and jitter must not let an old NoteOff kill the next NoteOn.
        for i in 0..5 {
            let t = i as f64 * 0.05;
            events.push(on(0, 60, 90, t));
            events.push(off(0, 60, t + 0.04));
        }
        // Couple of chords.
        for (base, pitches) in [(0.4, [60u8, 64, 67]), (1.0, [62, 65, 69])] {
            for p in pitches {
                events.push(on(0, p, 85, base));
                events.push(off(0, p, base + 0.3));
            }
        }
        let song = make_song(events);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 2024,
                amount: 1.0,
            },
        );

        // Simulate the MIDI stream per (channel, note): no NoteOn while already active,
        // no unmatched NoteOff, and every NoteOff strictly after its NoteOn.
        let mut active: BTreeMap<(u8, u8), f64> = BTreeMap::new();
        for te in &out.events {
            match te.event {
                MidiEvent::NoteOn { channel, note, .. } => {
                    assert!(
                        !active.contains_key(&(channel, note)),
                        "NoteOn at {} while previous note still active",
                        te.time_sec
                    );
                    active.insert((channel, note), te.time_sec);
                }
                MidiEvent::NoteOff { channel, note } => {
                    let on_t = active
                        .remove(&(channel, note))
                        .unwrap_or_else(|| panic!("orphan NoteOff at {}", te.time_sec));
                    assert!(
                        te.time_sec > on_t,
                        "NoteOff {} not after NoteOn {}",
                        te.time_sec,
                        on_t
                    );
                }
                _ => {}
            }
        }
        assert!(active.is_empty());
        for pair in out.events.windows(2) {
            assert!(pair[0].time_sec <= pair[1].time_sec);
        }
    }

    #[test]
    fn note_length_varies_but_respects_minimum() {
        let mut events = Vec::new();
        for i in 0..16 {
            let t = i as f64 * 0.5;
            events.push(on(0, 60 + (i % 7) as u8, 90, t));
            events.push(off(0, 60 + (i % 7) as u8, t + 0.36));
        }
        // Very short note: do not stretch it to the normal 30 ms floor.
        events.push(on(1, 72, 80, 0.2));
        events.push(off(1, 72, 0.205));
        let song = make_song(events);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 555,
                amount: 1.0,
            },
        );
        let ons = note_ons(&out, 0);
        let offs = note_offs(&out, 0);
        let orig_ons = note_ons(&song, 0);
        let orig_offs = note_offs(&song, 0);
        let pairs = ons
            .iter()
            .zip(offs.iter())
            .zip(orig_ons.iter().zip(orig_offs.iter()));
        for (((_, _, new_on), (_, new_off)), ((_, _, orig_on), (_, orig_off))) in pairs {
            let orig_dur = *orig_off - *orig_on;
            let new_dur = *new_off - *new_on;
            assert!(new_dur >= MIN_NOTE_LEN_SEC - 1e-9);
            assert!(
                new_dur >= orig_dur * LENGTH_FACTOR_MIN - 1e-9,
                "duration {new_dur} shortened too much from {orig_dur}"
            );
            assert!(
                new_dur <= orig_dur * LENGTH_FACTOR_MAX + 1e-9,
                "duration {new_dur} lengthened too much from {orig_dur}"
            );
        }
        let short_ons = note_ons(&out, 1);
        let short_offs = note_offs(&out, 1);
        assert!((0.005 - 1e-9..=0.005 * LENGTH_FACTOR_MAX + 1e-9)
            .contains(&(short_offs[0].1 - short_ons[0].2)));
    }

    #[test]
    fn chord_roll_is_staggered_and_capped() {
        let mut events = Vec::new();
        let pitches = [48u8, 55, 60, 64, 67, 72];
        for &p in &pitches {
            events.push(on(0, p, 90, 0.5));
            events.push(off(0, p, 1.0));
        }
        let song = make_song(events);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 314,
                amount: 1.0,
            },
        );
        let ons = note_ons(&out, 0);
        let mut by_pitch: BTreeMap<u8, f64> = BTreeMap::new();
        for (note, _, t) in ons {
            by_pitch.insert(note, t);
        }
        let times: Vec<f64> = pitches.iter().map(|p| by_pitch[p]).collect();
        let min_t = times.iter().cloned().fold(f64::INFINITY, f64::min);
        let max_t = times.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        assert!(
            max_t - min_t <= CHORD_ROLL_MAX_SPREAD_SEC + 1e-9,
            "chord spread {} exceeded cap",
            max_t - min_t
        );
        assert!(
            max_t - min_t > 0.020,
            "expected a noticeable roll at amount 1"
        );
        // Low-to-high roll: higher pitches are not earlier than lower ones.
        for w in times.windows(2) {
            assert!(w[0] <= w[1] + 1e-12);
        }
    }

    #[test]
    fn drum_channel_nearly_untouched() {
        let song = make_song(vec![
            on(9, 36, 100, 0.5),
            on(9, 42, 80, 0.5),
            on(9, 38, 95, 0.75),
            on(9, 46, 70, 1.0),
            on(9, 36, 100, 1.25),
        ]);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 77,
                amount: 1.0,
            },
        );
        let orig = note_ons(&song, 9);
        let transformed = note_ons(&out, 9);
        assert_eq!(orig.len(), transformed.len());
        for (&(_, _, orig_t), &(_, _, new_t)) in orig.iter().zip(transformed.iter()) {
            assert!(new_t >= 0.0);
            assert!(
                (new_t - orig_t).abs() <= DRUM_JITTER_SEC + 1e-9,
                "drum jitter {} exceeded cap",
                (new_t - orig_t).abs()
            );
        }
        // Simultaneous kick+hat stay aligned (shared shift, no roll).
        let kick = transformed.iter().find(|e| e.0 == 36 && e.2 < 0.8).unwrap();
        let hat = transformed.iter().find(|e| e.0 == 42).unwrap();
        assert!((kick.2 - hat.2).abs() < 1e-12);
    }

    #[test]
    fn phrase_cc11_inserted_and_resets_to_127() {
        let mut events = Vec::new();
        // Phrase 1: 0.0..1.2 s, phrase 2: 2.2..3.0 s (rest 1.0 s > 0.8 s splits them).
        for (start, end) in [(0.0, 0.4), (0.4, 0.8), (0.8, 1.2), (2.2, 2.6), (2.6, 3.0)] {
            events.push(on(0, 60, 88, start));
            events.push(off(0, 60, end));
        }
        let song = make_song(events);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 11,
                amount: 1.0,
            },
        );
        let cc11 = cc11_events(&out, 0);
        assert!(!cc11.is_empty(), "expected phrase CC11 events");
        assert!(cc11.iter().all(|&(_, v)| (1..=127).contains(&v)));
        assert!(
            cc11.iter().any(|&(_, v)| v <= 110),
            "arc should dip to ~0.85"
        );
        let last = cc11.last().unwrap();
        assert_eq!(last.1, 127, "channel must end at full expression");
        // Both phrase ends are reset to 127.
        for end in [1.2, 3.0] {
            assert!(
                cc11.iter()
                    .any(|&(t, v)| (t - end).abs() < 1e-9 && v == 127),
                "missing 127 reset at phrase end {end}"
            );
        }
        // Modest event count (about one per 150 ms plus resets).
        assert!(
            cc11.len() <= 40,
            "too many inserted CC11 events: {}",
            cc11.len()
        );
    }

    #[test]
    fn existing_cc11_is_respected() {
        let song = make_song(vec![
            cc(0, 11, 100, 0.0),
            on(0, 60, 90, 0.0),
            off(0, 60, 0.5),
            on(0, 62, 90, 0.5),
            off(0, 62, 1.0),
            on(1, 64, 88, 0.0),
            off(1, 64, 0.5),
            on(1, 65, 88, 0.5),
            off(1, 65, 1.0),
        ]);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 5,
                amount: 1.0,
            },
        );
        // Channel 0 authored CC11: untouched and no phrase CC11 added.
        let ch0 = cc11_events(&out, 0);
        assert_eq!(ch0, vec![(0.0, 100)]);
        // Channel 1 has no authored CC11: phrase CC11 is generated and resets to 127.
        let ch1 = cc11_events(&out, 1);
        assert!(!ch1.is_empty());
        assert_eq!(ch1.last().unwrap().1, 127);
        // Channel 2 has no notes: nothing inserted.
        assert!(cc11_events(&out, 2).is_empty());
    }
    #[test]
    fn setup_boundaries_and_original_tie_order_remain_intact() {
        let song = make_song(vec![
            TimedEvent {
                time_sec: 1.0,
                event: MidiEvent::ProgramChange {
                    channel: 0,
                    program: 40,
                },
            },
            on(0, 64, 80, 1.0),
            off(0, 64, 1.05),
            on(0, 64, 80, 1.05),
            cc(0, 64, 127, 1.05),
            off(0, 64, 1.2),
        ]);
        let config = HumanizeConfig {
            seed: 4,
            amount: 1.0,
        };
        let out = humanize_song(&song, &config);
        let orig_like: Vec<_> = out
            .events
            .iter()
            .filter(|e| !matches!(e.event, MidiEvent::ControlChange { cc: 11, .. }))
            .collect();
        for (got, expected) in orig_like.iter().zip(&song.events) {
            assert_eq!(got.time_sec, expected.time_sec);
            assert_eq!(
                std::mem::discriminant(&got.event),
                std::mem::discriminant(&expected.event)
            );
        }
        assert_eq!(orig_like.len(), song.events.len());
    }

    #[test]
    fn near_simultaneous_drums_keep_their_spacing() {
        let song = make_song(vec![
            on(9, 42, 72, 0.5),
            on(9, 36, 100, 0.507),
            off(9, 42, 0.55),
            off(9, 36, 0.557),
        ]);
        let out = humanize_song(
            &song,
            &HumanizeConfig {
                seed: 13,
                amount: 1.0,
            },
        );
        let ons = note_ons(&out, 9);
        let offs = note_offs(&out, 9);
        assert!((ons[1].2 - ons[0].2 - 0.007).abs() < 1e-9);
        for (on, off) in ons.iter().zip(offs.iter()) {
            assert!((off.1 - on.2 - 0.05).abs() < 1e-9);
        }
    }
    #[test]
    fn long_phrases_share_an_interior_budget_but_all_retain_boundaries() {
        let mut events = Vec::new();
        for i in 0..5 {
            let start = i as f64 * 3000.0;
            events.push(on(0, 60, 100, start));
            events.push(off(0, 60, start + 2500.0));
        }
        let out = humanize_song(&make_song(events), &HumanizeConfig::default());
        let expression = cc11_events(&out, 0);
        assert!(expression.len() <= MAX_INTERIOR_CC_PER_CHANNEL + 10);
        for (_, _, start) in note_ons(&out, 0) {
            assert!(expression
                .iter()
                .any(|&(time, value)| time == start && value < 127));
        }
        for (_, end) in note_offs(&out, 0) {
            assert!(expression
                .iter()
                .any(|&(time, value)| time == end && value == 127));
        }
    }
}
