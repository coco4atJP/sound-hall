//! In-place iterative radix-2 complex FFT (split real/imaginary arrays).

pub(crate) struct Fft {
    n: usize,
    /// Twiddles laid out per pass: the pass with half-length `h` uses `[h − 1, 2h − 1)`,
    /// so its inner loop reads them contiguously (and vectorises).
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
    rev: Vec<u32>,
}

impl Fft {
    /// `n` must be a power of two.
    pub fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2);
        let bits = n.trailing_zeros();
        let rev = (0..n as u32)
            .map(|i| i.reverse_bits() >> (32 - bits))
            .collect();
        let mut tw_re = Vec::with_capacity(n);
        let mut tw_im = Vec::with_capacity(n);
        let mut half = 1;
        while half < n {
            for j in 0..half {
                let a = -core::f64::consts::PI * j as f64 / half as f64;
                tw_re.push(a.cos() as f32);
                tw_im.push(a.sin() as f32);
            }
            half *= 2;
        }
        Self {
            n,
            tw_re,
            tw_im,
            rev,
        }
    }

    /// Number of steps of one transform (bit reversal, then one butterfly pass per bit).
    pub fn steps(&self) -> usize {
        self.n.trailing_zeros() as usize + 1
    }

    /// Runs one step of a transform, so a long transform can be spread over time.
    /// `sign` is 1 for the forward kernel, −1 for the inverse (unscaled).
    pub fn step(&self, re: &mut [f32], im: &mut [f32], sign: f32, step: usize) {
        let n = self.n;
        if step == 0 {
            for (i, &rev_j) in self.rev[..n].iter().enumerate() {
                let j = rev_j as usize;
                if j > i {
                    re.swap(i, j);
                    im.swap(i, j);
                }
            }
            return;
        }
        let half = 1usize << (step - 1);
        let wr = &self.tw_re[half - 1..2 * half - 1];
        let wi = &self.tw_im[half - 1..2 * half - 1];
        for (re, im) in re[..n]
            .chunks_exact_mut(2 * half)
            .zip(im[..n].chunks_exact_mut(2 * half))
        {
            let (ar, br) = re.split_at_mut(half);
            let (ai, bi) = im.split_at_mut(half);
            for j in 0..half {
                let (w_r, w_i) = (wr[j], wi[j] * sign);
                let tr = br[j] * w_r - bi[j] * w_i;
                let ti = br[j] * w_i + bi[j] * w_r;
                br[j] = ar[j] - tr;
                bi[j] = ai[j] - ti;
                ar[j] += tr;
                ai[j] += ti;
            }
        }
    }

    fn run(&self, re: &mut [f32], im: &mut [f32], sign: f32) {
        for step in 0..self.steps() {
            self.step(re, im, sign, step);
        }
    }

    /// Forward transform (`e^{-i}` kernel), unscaled.
    pub fn forward(&self, re: &mut [f32], im: &mut [f32]) {
        self.run(re, im, 1.0);
    }

    /// Inverse transform (`e^{+i}` kernel), scaled by `1/n`.
    pub fn inverse(&self, re: &mut [f32], im: &mut [f32]) {
        self.run(re, im, -1.0);
        let k = 1.0 / self.n as f32;
        for (r, i) in re.iter_mut().zip(im.iter_mut()) {
            *r *= k;
            *i *= k;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_roundtrip_and_tone() {
        let n = 64;
        let fft = Fft::new(n);
        let mut re: Vec<f32> = (0..n)
            .map(|i| (2.0 * core::f32::consts::PI * 5.0 * i as f32 / n as f32).cos())
            .collect();
        let orig = re.clone();
        let mut im = vec![0.0; n];
        fft.forward(&mut re, &mut im);
        assert!((re[5] - n as f32 / 2.0).abs() < 1e-3);
        assert!((re[n - 5] - n as f32 / 2.0).abs() < 1e-3);
        assert!(re[6].abs() < 1e-3);
        fft.inverse(&mut re, &mut im);
        for (a, b) in re.iter().zip(&orig) {
            assert!((a - b).abs() < 1e-5);
        }
    }
}
