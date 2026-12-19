//! Quarter-note positions are integrated once, globally. A ramp is linear in
//! beats (not seconds), so even notes crossing multiple changes stay aligned.

#[derive(Clone, Debug)]
struct Point {
    beat: f64,
    bpm: f64,
    seconds: f64,
    slope: f64,
}

impl Point {
    fn at(&self, beat: f64) -> f64 {
        let beats = beat - self.beat;
        let seconds = if self.slope == 0.0 {
            60.0 * beats / self.bpm
        } else {
            60.0 * (beats * self.slope / self.bpm).ln_1p() / self.slope
        };
        self.seconds + seconds
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct TempoMap(Vec<Point>);

impl TempoMap {
    pub fn insert(&mut self, beat: f64, bpm: f64, ramp: bool) -> Result<(), String> {
        let mut seconds = 0.0;
        if let Some(prev) = self.0.last_mut() {
            if beat - prev.beat < 0.000001 {
                return Err("tempo positions must increase by at least 0.000001 beat".into());
            }
            if ramp {
                prev.slope = (bpm - prev.bpm) / (beat - prev.beat);
            }
            seconds = prev.at(beat);
        } else if beat != 0.0 || ramp {
            return Err("start the tempo map with 'tempo 0 BPM'".into());
        }
        self.0.push(Point {
            beat,
            bpm,
            seconds,
            slope: 0.0,
        });
        Ok(())
    }

    pub fn seconds(&self, beat: f64) -> f64 {
        let i = self.0.partition_point(|p| p.beat <= beat);
        if i == 0 {
            beat * 0.5
        } else {
            self.0[i - 1].at(beat)
        }
    }

    // Inverse of Point::at. Use expm1/ln1p to retain precision on almost flat ramps.
    pub fn beat(&self, seconds: f64) -> f64 {
        let i = self.0.partition_point(|p| p.seconds <= seconds);
        if i == 0 {
            return seconds * 2.0;
        }
        let p = &self.0[i - 1];
        let dt = (seconds - p.seconds) / 60.0;
        p.beat
            + if p.slope == 0.0 {
                dt * p.bpm
            } else {
                (dt * p.slope).exp_m1() * p.bpm / p.slope
            }
    }
}
