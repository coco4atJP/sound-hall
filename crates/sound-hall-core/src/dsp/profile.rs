//! Measured spectral envelopes.
//!
//! A [`SpectralProfile`] is a gain over frequency that changes with the key played and with
//! how hard it is played, fitted offline to recordings of a real instrument. It lets a model
//! keep its own mechanics (how partials are excited, beat and decay) while its spectral
//! balance follows what microphones actually heard. It is instrument-neutral: any model that
//! builds its sound from modes or partials can weight each one by `curve.gain(freq)`; the
//! instrument supplies only the table.

/// Gain table in dB on a `keys × velocities × freqs` grid (row-major in that order).
/// Interpolation is linear in key and velocity and in log-frequency; outside the grid the
/// edge values hold.
#[derive(Debug)]
pub struct SpectralProfile {
    /// Ascending MIDI key numbers of the grid.
    pub keys: &'static [f32],
    /// Ascending normalised velocities (0–1) of the grid.
    pub velocities: &'static [f32],
    /// Ascending frequencies (Hz) of the grid.
    pub freqs: &'static [f32],
    /// Gains (dB), `keys.len() × velocities.len() × freqs.len()` values.
    pub db: &'static [f32],
}

/// Position of `x` on an ascending grid: lower index and weight of the upper neighbour.
fn locate(grid: &[f32], x: f32) -> (usize, f32) {
    if grid.len() < 2 || !x.is_finite() || x <= grid[0] {
        return (0, 0.0);
    }
    let last = grid.len() - 1;
    if x >= grid[last] {
        return (last - 1, 1.0);
    }
    let i = grid.partition_point(|&g| g <= x) - 1;
    (i, (x - grid[i]) / (grid[i + 1] - grid[i]))
}

impl SpectralProfile {
    /// The gain curve over frequency for one key and velocity.
    pub fn curve(&self, key: f32, velocity: f32) -> SpectralCurve {
        let nf = self.freqs.len();
        let nv = self.velocities.len();
        let (ki, kw) = locate(self.keys, key);
        let (vi, vw) = locate(self.velocities, velocity);
        let row = |k: usize, v: usize| {
            let k = k.min(self.keys.len() - 1);
            let v = v.min(nv - 1);
            &self.db[(k * nv + v) * nf..(k * nv + v + 1) * nf]
        };
        let db = (0..nf)
            .map(|j| {
                let a = row(ki, vi)[j] * (1.0 - vw) + row(ki, vi + 1)[j] * vw;
                let b = row(ki + 1, vi)[j] * (1.0 - vw) + row(ki + 1, vi + 1)[j] * vw;
                a * (1.0 - kw) + b * kw
            })
            .collect();
        SpectralCurve {
            log_freqs: self.freqs.iter().map(|f| f.log2()).collect(),
            db,
        }
    }
}

/// A profile evaluated for one key and velocity.
#[derive(Clone, Debug)]
pub struct SpectralCurve {
    log_freqs: Vec<f32>,
    db: Vec<f32>,
}

impl SpectralCurve {
    /// Gain in dB at `freq` (Hz).
    pub fn gain_db(&self, freq: f32) -> f32 {
        let (i, w) = locate(&self.log_freqs, freq.max(1.0).log2());
        let j = (i + 1).min(self.db.len() - 1);
        self.db[i] * (1.0 - w) + self.db[j] * w
    }

    /// Linear amplitude gain at `freq` (Hz).
    pub fn gain(&self, freq: f32) -> f32 {
        10.0_f32.powf(self.gain_db(freq) / 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static P: SpectralProfile = SpectralProfile {
        keys: &[40.0, 80.0],
        velocities: &[0.0, 1.0],
        freqs: &[100.0, 1000.0],
        db: &[0.0, -10.0, 0.0, -20.0, 6.0, -4.0, 6.0, -14.0],
    };

    #[test]
    fn interpolates_in_key_velocity_and_log_frequency() {
        let c = P.curve(60.0, 0.5);
        assert!((c.gain_db(100.0) - 3.0).abs() < 1e-4);
        assert!((c.gain_db(1000.0) - -12.0).abs() < 1e-4);
        // Halfway in log-frequency.
        assert!((c.gain_db(316.227_77) - -4.5).abs() < 1e-3);
        // Edges hold.
        assert!((c.gain_db(20.0) - 3.0).abs() < 1e-4);
        assert!((P.curve(10.0, 2.0).gain_db(5000.0) - -20.0).abs() < 1e-4);
    }
}
