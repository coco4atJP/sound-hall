//! Offline measurements of rendered interleaved stereo. These describe the signal,
//! including time, spectral balance and levels, without normalisation or limiting.

use crate::dsp::fft::Fft;
use std::f64::consts::PI;

/// Broadband power fractions use `[0,60), [60,250), ... [10000,Nyquist]` Hz.
pub const BAND_EDGES_HZ: [u32; 5] = [60, 250, 1000, 4000, 10000];

/// A missing level means no measurable energy (or too little data for the meter).
/// `to_json` represents missing measurements as `null`.
#[derive(Clone, Debug)]
pub struct AudioReport {
    pub sample_rate: u32,
    pub frames: usize,
    pub peak_dbfs: Option<f64>,
    /// First frame reaching the highest sample amplitude in either channel.
    pub peak_frame: Option<usize>,
    /// 4× windowed-sinc reconstruction estimate, including the original samples.
    pub true_peak_dbtp: Option<f64>,
    /// Mean-square power averaged over both channels, including silence.
    pub rms_dbfs: Option<f64>,
    /// Gated, K-weighted stereo loudness. Requires at least 400 ms at 8 kHz or higher.
    pub integrated_lufs: Option<f64>,
    /// Sample peak minus RMS, in dB.
    pub crest_db: Option<f64>,
    /// Pearson correlation after subtracting each channel's mean.
    pub correlation: Option<f64>,
    /// Power lost folding to (L+R)/2 relative to stereo RMS, capped at 120 dB.
    pub mono_loss_db: Option<f64>,
    /// Signed mean amplitudes `[left, right]`.
    pub dc_offset: [f64; 2],
    /// Number of individual finite samples at or beyond full scale.
    pub clipped_samples: usize,
    /// Non-finite samples (measured as zero) plus any unmatched final sample.
    pub invalid_samples: usize,
    /// RMS of the final 50 ms, or of the entire signal if shorter.
    pub tail_rms_dbfs: Option<f64>,
    /// Peak of the very last stereo frame, i.e. the step to digital silence.
    pub end_dbfs: Option<f64>,
    /// Consecutive final frames with both channels below -80 dBFS.
    pub trailing_silent_frames: usize,
    /// DC-removed stereo power fractions split at [`BAND_EDGES_HZ`], or all zeros.
    pub band_energy: [f64; 6],
}

impl AudioReport {
    /// Compact JSON with the same field names as [`AudioReport`] plus `band_edges_hz`.
    pub fn to_json(&self) -> String {
        let number = |v: Option<f64>| {
            v.filter(|x| x.is_finite())
                .map_or_else(|| "null".to_owned(), |x| x.to_string())
        };
        format!(
            concat!(
                "{{\"sample_rate\":{},\"frames\":{},\"peak_dbfs\":{},\"peak_frame\":{},",
                "\"true_peak_dbtp\":{},\"rms_dbfs\":{},\"integrated_lufs\":{},\"crest_db\":{},",
                "\"correlation\":{},\"mono_loss_db\":{},\"dc_offset\":[{}],",
                "\"clipped_samples\":{},\"invalid_samples\":{},\"tail_rms_dbfs\":{},",
                "\"end_dbfs\":{},\"trailing_silent_frames\":{},",
                "\"band_edges_hz\":{:?},\"band_energy\":[{}]}}"
            ),
            self.sample_rate,
            self.frames,
            number(self.peak_dbfs),
            self.peak_frame
                .map_or_else(|| "null".into(), |v| v.to_string()),
            number(self.true_peak_dbtp),
            number(self.rms_dbfs),
            number(self.integrated_lufs),
            number(self.crest_db),
            number(self.correlation),
            number(self.mono_loss_db),
            self.dc_offset.map(|v| number(Some(v))).join(","),
            self.clipped_samples,
            self.invalid_samples,
            number(self.tail_rms_dbfs),
            number(self.end_dbfs),
            self.trailing_silent_frames,
            BAND_EDGES_HZ,
            self.band_energy.map(|v| number(Some(v))).join(","),
        )
    }
}

fn power_db(power: f64) -> Option<f64> {
    (power > 0.0).then(|| 10.0 * power.log10())
}

fn finite(x: f32) -> f64 {
    if x.is_finite() {
        x as f64
    } else {
        0.0
    }
}

/// Measure a render without changing the playback path. Time-dependent meters are
/// unavailable for a zero sample rate. Incomplete stereo frames are ignored and counted.
pub fn analyze(stereo: &[f32], sample_rate: u32) -> AudioReport {
    let frames = stereo.len() / 2;
    let n = frames.max(1) as f64;
    let tail_frames = frames.min(sample_rate.div_ceil(20) as usize);
    let mut peak = 0.0_f64;
    let mut peak_frame = None;
    let mut end = 0.0;
    let mut power = 0.0;
    let mut mono_power = 0.0;
    let mut tail_power = 0.0;
    let mut dc = [0.0; 2];
    let (mut ll, mut rr, mut lr) = (0.0, 0.0, 0.0);
    let mut clipped_samples = 0;
    let mut invalid_samples = stereo.len() % 2;
    let mut trailing_silent_frames = 0;

    for (i, pair) in stereo.as_chunks::<2>().0.iter().enumerate() {
        let [l, r] = [finite(pair[0]), finite(pair[1])];
        invalid_samples += usize::from(!pair[0].is_finite()) + usize::from(!pair[1].is_finite());
        clipped_samples += usize::from(l.abs() >= 1.0) + usize::from(r.abs() >= 1.0);
        end = l.abs().max(r.abs());
        if end > peak {
            peak = end;
            peak_frame = Some(i);
        }
        if end < 1e-4 {
            trailing_silent_frames += 1;
        } else {
            trailing_silent_frames = 0;
        }
        let p = (l * l + r * r) * 0.5;
        power += p;
        mono_power += (l + r).powi(2) * 0.25;
        if i >= frames - tail_frames {
            tail_power += p;
        }
        // Online covariance keeps quiet signals with a large DC component meaningful.
        let (dl, dr) = (l - dc[0], r - dc[1]);
        dc[0] += dl / (i + 1) as f64;
        dc[1] += dr / (i + 1) as f64;
        ll += dl * (l - dc[0]);
        rr += dr * (r - dc[1]);
        lr += dl * (r - dc[1]);
    }

    let peak_dbfs = power_db(peak * peak);
    let rms_dbfs = power_db(power / n);
    AudioReport {
        sample_rate,
        frames,
        peak_dbfs,
        peak_frame,
        true_peak_dbtp: power_db(intersample_peak(stereo, peak).powi(2)),
        rms_dbfs,
        integrated_lufs: gated_lufs(&loudness_blocks(stereo, sample_rate), 0.0),
        crest_db: peak_dbfs.zip(rms_dbfs).map(|(p, r)| p - r),
        correlation: (ll > 0.0 && rr > 0.0).then(|| (lr / (ll * rr).sqrt()).clamp(-1.0, 1.0)),
        mono_loss_db: (power > 0.0).then(|| -10.0 * (mono_power / power).clamp(1e-12, 1.0).log10()),
        dc_offset: dc,
        clipped_samples,
        invalid_samples,
        tail_rms_dbfs: power_db(tail_power / tail_frames.max(1) as f64),
        end_dbfs: power_db(end * end),
        trailing_silent_frames,
        band_energy: band_energy(stereo, sample_rate, peak, dc),
    }
}

// Three fractional-delay FIR phases plus the original sample grid. A Blackman
// window bounds ringing. Extend the signal with silence at both clip boundaries.
fn intersample_peak(stereo: &[f32], mut peak: f64) -> f64 {
    if peak == 0.0 {
        return 0.0;
    }
    const TAPS: usize = 24;
    let mut kernel = [[0.0; TAPS]; 3];
    for (phase, weights) in kernel.iter_mut().enumerate() {
        for (i, w) in weights.iter_mut().enumerate() {
            let x = i as f64 - (TAPS / 2 - 1) as f64 - (phase + 1) as f64 * 0.25;
            let a = 2.0 * PI * x / TAPS as f64;
            *w = (PI * x).sin() / (PI * x) * (0.42 + 0.5 * a.cos() + 0.08 * (2.0 * a).cos());
        }
        let sum = weights.iter().sum::<f64>();
        for w in weights {
            *w /= sum;
        }
    }
    let mut taps = [[0.0; 2]; TAPS];
    let pairs = stereo
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| [finite(p[0]), finite(p[1])]);
    for frame in pairs.chain(std::iter::repeat_n([0.0; 2], TAPS - 1)) {
        taps.copy_within(1.., 0);
        taps[TAPS - 1] = frame;
        for weights in &kernel {
            let (mut l, mut r) = (0.0, 0.0);
            for (x, w) in taps.iter().zip(weights) {
                l += x[0] * w;
                r += x[1] * w;
            }
            peak = peak.max(l.abs()).max(r.abs());
        }
    }
    peak
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

// K-weighting in two stages: high shelf and RLB high pass. Prewarp the poles
// for the actual sample rate rather than applying the 48 kHz taps to every rate.
fn k_weighting(sr: f64) -> [Biquad; 2] {
    let stage = |freq: f64, q: f64, shelf: bool| {
        let k = (PI * freq / sr).tan();
        let d = 1.0 + k / q + k * k;
        let a = [2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d];
        let b = if shelf {
            let h = 10.0_f64.powf(3.999843853973347 / 20.0);
            let m = h.powf(0.4996667741545416);
            [
                (h + m * k / q + k * k) / d,
                2.0 * (k * k - h) / d,
                (h - m * k / q + k * k) / d,
            ]
        } else {
            [1.0, -2.0, 1.0]
        };
        Biquad { b, a, z: [0.0; 2] }
    };
    [
        stage(1681.974450955533, 0.7071752369554196, true),
        stage(38.13547087602444, 0.5003270373238773, false),
    ]
}

fn loudness_blocks(stereo: &[f32], sr: u32) -> Vec<f64> {
    let frames = stereo.len() / 2;
    if sr < 8000 || frames < (0.4 * sr as f64).round() as usize {
        return Vec::new();
    }
    let mut filters = [k_weighting(sr as f64); 2];
    let mut energies = Vec::new();
    // Round each boundary independently (at e.g. 11025 Hz, the hops alternate).
    let mut start = 0;
    for block in 1usize.. {
        let end = (block as f64 * sr as f64 / 10.0).round() as usize;
        if end > frames {
            break;
        }
        let mut power = 0.0;
        for frame in stereo[2 * start..2 * end].as_chunks::<2>().0 {
            for (x, [shelf, high_pass]) in frame.iter().zip(&mut filters) {
                let y = high_pass.tick(shelf.tick(finite(*x)));
                power += y * y;
            }
        }
        energies.push((power, end - start));
        start = end;
    }
    // Complete 400 ms blocks only, 75% overlap.
    energies
        .windows(4)
        .map(|block| {
            block.iter().map(|&(p, _)| p).sum::<f64>()
                / block.iter().map(|&(_, n)| n).sum::<usize>() as f64
        })
        .collect()
}

fn gated_lufs(blocks: &[f64], gain_db: f64) -> Option<f64> {
    // Move the absolute gate instead of rescaling all samples. The relative
    // gate must be recomputed each time a quiet block crosses that threshold.
    let absolute = 10.0_f64.powf((-70.0 + 0.691 - gain_db) / 10.0);
    let gated_mean = |gate: f64| {
        let mut sum = 0.0;
        let mut count = 0;
        for &power in blocks {
            if power >= gate {
                sum += power;
                count += 1;
            }
        }
        (count > 0).then(|| sum / count as f64)
    };
    let relative = 0.1 * gated_mean(absolute)?;
    Some(gain_db - 0.691 + power_db(gated_mean(absolute.max(relative))?)?)
}

/// Estimate one constant gain in dB, subject to an interpolated true-peak cap.
/// Returns (gain, peak_limited). A missing loudness target only attenuates
/// peaks. Silence or a sub-400 ms clip cannot be matched by loudness.
pub fn match_gain_db(
    stereo: &[f32],
    sr: u32,
    target_lufs: Option<f64>,
    peak_dbtp: f64,
) -> Option<(f64, bool)> {
    if !peak_dbtp.is_finite() || target_lufs.is_some_and(|x| !x.is_finite()) {
        return None;
    }
    let peak = stereo.iter().fold(0.0_f64, |m, &x| m.max(finite(x).abs()));
    let ceiling = power_db(intersample_peak(stereo, peak).powi(2)).map_or(0.0, |p| peak_dbtp - p);
    let Some(target) = target_lufs else {
        return Some((ceiling.min(0.0), ceiling < 0.0));
    };
    let blocks = loudness_blocks(stereo, sr);
    let mut proposed = target - gated_lufs(&blocks, 0.0)?;
    // Gating is discontinuous. Keep the closest reachable level if two
    // different sets of audible blocks alternate around a boundary.
    let mut best = (0.0, false);
    let mut error = f64::INFINITY;
    for _ in 0..8 {
        let gain = proposed.min(ceiling);
        let Some(actual) = gated_lufs(&blocks, gain) else {
            break;
        };
        let delta = target - actual;
        if delta.abs() < error {
            error = delta.abs();
            best = (gain, proposed > ceiling);
        }
        if error < 0.001 || (gain == ceiling && delta > 0.0) {
            break;
        }
        proposed = gain + delta;
    }
    error.is_finite().then_some(best)
}

// L and R are packed into the real and imaginary parts of one FFT. Summing
// conjugate frequency pairs cancels the cross terms, preserving anti-phase bass.
fn band_energy(stereo: &[f32], sr: u32, peak: f64, dc: [f64; 2]) -> [f64; 6] {
    let mut bands = [0.0; 6];
    if sr == 0 || peak == 0.0 {
        return bands;
    }
    let n = (sr as usize / 12).clamp(256, 16384).next_power_of_two();
    let hop = n / 4;
    let fft = Fft::new(n);
    let hann: Vec<_> = (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos())
        .collect();
    let bins: Vec<_> = (0..n)
        .map(|i| {
            let hz = i.min(n - i) as f64 * sr as f64 / n as f64;
            BAND_EDGES_HZ.partition_point(|&f| f as f64 <= hz)
        })
        .collect();
    let (mut re, mut im) = (vec![0.0; n], vec![0.0; n]);
    // The squared Hann windows add to a constant with 75% overlap. Pad the
    // first and last hops too, so a transient at frame zero is not lost.
    let frames = stereo.len() / 2;
    for end in (hop..frames + n).step_by(hop) {
        re.fill(0.0);
        im.fill(0.0);
        for i in end.saturating_sub(n)..end.min(frames) {
            let j = i + n - end;
            let gain = hann[j] / peak;
            re[j] = ((finite(stereo[2 * i]) - dc[0]) * gain) as f32;
            im[j] = ((finite(stereo[2 * i + 1]) - dc[1]) * gain) as f32;
        }
        fft.forward(&mut re, &mut im);
        for i in 0..n {
            bands[bins[i]] += (re[i] as f64).powi(2) + (im[i] as f64).powi(2);
        }
    }
    let total = bands.iter().sum::<f64>();
    if total > 0.0 {
        for b in &mut bands {
            *b /= total;
        }
    }
    bands
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(sr: u32, frames: u32, f: impl Fn(f64) -> [f64; 2]) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| f(i as f64 / sr as f64).map(|x| x as f32))
            .collect()
    }

    #[test]
    fn silence_and_malformed_input_produce_json_without_infinities() {
        for (samples, sr) in [(&[][..], 0), (&[0.0; 6400][..], 8000)] {
            let report = analyze(samples, sr);
            assert!(report.integrated_lufs.is_none());
            assert!(report.peak_dbfs.is_none());
            assert!(report.correlation.is_none());
            assert_eq!(report.band_energy, [0.0; 6]);
            assert_eq!(report.trailing_silent_frames, samples.len() / 2);
            assert!(report.to_json().contains("\"rms_dbfs\":null"));
        }
        let report = analyze(&[f32::NAN, 1.0, -1.2, f32::INFINITY, 0.1], 48000);
        assert_eq!(report.frames, 2);
        assert_eq!(report.invalid_samples, 3);
        assert_eq!(report.clipped_samples, 2);
        assert_eq!(report.peak_frame, Some(1));
        assert_eq!(report.dc_offset[1], 0.5);
        assert!(!report.to_json().contains("NaN"));
        assert!(!report.to_json().contains("inf"));
    }

    #[test]
    fn k_weighted_gating_matches_stereo_reference() {
        let tone = |t: f64| [0.1 * (2.0 * PI * 1000.0 * t).sin(); 2];
        let x = stereo(11025, 4410, tone);
        assert!(analyze(&x[..x.len() - 2], 11025).integrated_lufs.is_none());
        let a = analyze(&x, 11025);
        assert!((a.integrated_lufs.unwrap() + 20.0).abs() < 0.1);
        assert!((a.crest_db.unwrap() - 3.01).abs() < 0.01);
        assert_eq!(a.mono_loss_db, Some(0.0));

        // Independent FFmpeg ebur128 reference: -14.6 LUFS. The last two
        // seconds are 34 dB quieter and excluded by the relative gate.
        let x = stereo(48000, 144000, |t| {
            let sin = |f: f64| (2.0 * PI * t * f).sin();
            let g = if t < 1.0 { 1.0 } else { 0.02 };
            [
                g * (0.3 * sin(50.0) + 0.04 * (2.0 * PI * t * 2000.0).cos()),
                g * (0.15 * sin(2800.0) + 0.1 * sin(40.0)),
            ]
        });
        let a = analyze(&x, 48000);
        assert!((a.integrated_lufs.unwrap() + 14.6).abs() < 0.08);
        assert!((a.true_peak_dbtp.unwrap() + 9.4).abs() < 0.08);
    }

    #[test]
    fn detects_intersample_overload_with_no_clipped_samples() {
        let x = stereo(48000, 4800, |t| {
            let fade = (100.0 * t.min(0.1 - t)).min(1.0);
            [1.1 * fade * (2.0 * PI * 12000.0 * t + PI * 0.25).sin(); 2]
        });
        let a = analyze(&x, 48000);
        assert_eq!(a.clipped_samples, 0);
        assert!(a.peak_dbfs.unwrap() < -2.0);
        assert!((a.true_peak_dbtp.unwrap() - 0.83).abs() < 0.02);
        assert!(a.band_energy[5] > 0.999);
    }

    #[test]
    fn anti_phase_is_audible_in_stereo_and_cancels_in_mono() {
        let mut x = stereo(16000, 4000, |t| {
            let tone = (2.0 * PI * t * 140.0).sin();
            [tone, -tone]
        });
        x.extend([0.0; 1600]);
        let a = analyze(&x, 16000);
        assert!((a.correlation.unwrap() + 1.0).abs() < 1e-10);
        assert_eq!(a.mono_loss_db, Some(120.0));
        assert!(a.band_energy[1] > 0.995);
        assert!((a.band_energy.iter().sum::<f64>() - 1.0).abs() < 1e-10);
        assert_eq!(a.trailing_silent_frames, 800);
        assert!(a.tail_rms_dbfs.is_none() && a.end_dbfs.is_none());
    }
}
