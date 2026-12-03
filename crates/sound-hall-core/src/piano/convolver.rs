//! Low-latency stereo convolution with long impulse responses.
//!
//! Two uniformly partitioned overlap-save stages: a 64-sample head stage covers the
//! first 1024 taps (64 samples of latency, ~1.5 ms) and a 1024-sample tail stage covers
//! the rest. Left and right are packed into the real and imaginary parts of one complex
//! FFT, so both channels cost a single transform per block.

use super::fft::Fft;

/// One uniformly partitioned overlap-save stage on a packed stereo signal.
struct Upols {
    b: usize,
    n: usize,
    fft: Fft,
    parts: usize,
    // Per partition, `Y = A·Z + B·conj(Z[n-k])` maps the packed input spectrum `Z` to the
    // packed output spectrum; A = (HL + HR)/2, B = (HL − HR)/2.
    a_re: Vec<f32>,
    a_im: Vec<f32>,
    b_re: Vec<f32>,
    b_im: Vec<f32>,
    fdl_re: Vec<f32>,
    fdl_im: Vec<f32>,
    fdl_pos: usize,
    in_re: Vec<f32>,
    in_im: Vec<f32>,
    acc_re: Vec<f32>,
    acc_im: Vec<f32>,
}

impl Upols {
    fn new(ir_l: &[f32], ir_r: &[f32], b: usize) -> Self {
        let n = 2 * b;
        let fft = Fft::new(n);
        let len = ir_l.len().max(ir_r.len()).max(1);
        let parts = len.div_ceil(b);
        let mut a_re = vec![0.0; parts * n];
        let mut a_im = vec![0.0; parts * n];
        let mut b_re = vec![0.0; parts * n];
        let mut b_im = vec![0.0; parts * n];
        let mut hl_re = vec![0.0; n];
        let mut hl_im = vec![0.0; n];
        let mut hr_re = vec![0.0; n];
        let mut hr_im = vec![0.0; n];
        for p in 0..parts {
            for v in hl_re
                .iter_mut()
                .chain(hl_im.iter_mut())
                .chain(hr_re.iter_mut())
                .chain(hr_im.iter_mut())
            {
                *v = 0.0;
            }
            for i in 0..b {
                hl_re[i] = ir_l.get(p * b + i).copied().unwrap_or(0.0);
                hr_re[i] = ir_r.get(p * b + i).copied().unwrap_or(0.0);
            }
            fft.forward(&mut hl_re, &mut hl_im);
            fft.forward(&mut hr_re, &mut hr_im);
            let o = p * n;
            for k in 0..n {
                a_re[o + k] = 0.5 * (hl_re[k] + hr_re[k]);
                a_im[o + k] = 0.5 * (hl_im[k] + hr_im[k]);
                b_re[o + k] = 0.5 * (hl_re[k] - hr_re[k]);
                b_im[o + k] = 0.5 * (hl_im[k] - hr_im[k]);
            }
        }
        Self {
            b,
            n,
            fft,
            parts,
            a_re,
            a_im,
            b_re,
            b_im,
            fdl_re: vec![0.0; parts * n],
            fdl_im: vec![0.0; parts * n],
            fdl_pos: 0,
            in_re: vec![0.0; n],
            in_im: vec![0.0; n],
            acc_re: vec![0.0; n],
            acc_im: vec![0.0; n],
        }
    }

    fn reset(&mut self) {
        for v in self
            .fdl_re
            .iter_mut()
            .chain(self.fdl_im.iter_mut())
            .chain(self.in_re.iter_mut())
            .chain(self.in_im.iter_mut())
        {
            *v = 0.0;
        }
    }

    /// Filters one block of `b` samples per channel; results are *added* to `out_*`.
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let (b, n) = (self.b, self.n);
        // Slide the input window: [previous block | new block]
        self.in_re.copy_within(b..n, 0);
        self.in_im.copy_within(b..n, 0);
        self.in_re[b..].copy_from_slice(&in_l[..b]);
        self.in_im[b..].copy_from_slice(&in_r[..b]);

        self.fdl_pos = (self.fdl_pos + self.parts - 1) % self.parts;
        let o = self.fdl_pos * n;
        self.fdl_re[o..o + n].copy_from_slice(&self.in_re);
        self.fdl_im[o..o + n].copy_from_slice(&self.in_im);
        {
            let (zr, zi) = (&mut self.fdl_re[o..o + n], &mut self.fdl_im[o..o + n]);
            self.fft.forward(zr, zi);
        }

        self.acc_re.fill(0.0);
        self.acc_im.fill(0.0);
        for p in 0..self.parts {
            let slot = (self.fdl_pos + p) % self.parts;
            let z_re = &self.fdl_re[slot * n..slot * n + n];
            let z_im = &self.fdl_im[slot * n..slot * n + n];
            let po = p * n;
            let (ar, ai) = (&self.a_re[po..po + n], &self.a_im[po..po + n]);
            let (br, bi) = (&self.b_re[po..po + n], &self.b_im[po..po + n]);
            for k in 0..n {
                let m = (n - k) & (n - 1);
                // conj(Z[n-k])
                let cr = z_re[m];
                let ci = -z_im[m];
                self.acc_re[k] += ar[k] * z_re[k] - ai[k] * z_im[k] + br[k] * cr - bi[k] * ci;
                self.acc_im[k] += ar[k] * z_im[k] + ai[k] * z_re[k] + br[k] * ci + bi[k] * cr;
            }
        }
        self.fft.inverse(&mut self.acc_re, &mut self.acc_im);
        for i in 0..b {
            out_l[i] += self.acc_re[b + i];
            out_r[i] += self.acc_im[b + i];
        }
    }
}

const HEAD_BLOCK: usize = 64;
const TAIL_BLOCK: usize = 1024;
/// Taps handled by the head stage; the tail stage starts here (must be ≥ `TAIL_BLOCK`).
const HEAD_TAPS: usize = 1024;
const RING: usize = 4096;

/// Sample-by-sample stereo convolver with `HEAD_BLOCK` samples of latency.
pub struct StereoConvolver {
    head: Upols,
    tail: Option<Upols>,
    head_l: Vec<f32>,
    head_r: Vec<f32>,
    tail_l: Vec<f32>,
    tail_r: Vec<f32>,
    head_fill: usize,
    tail_fill: usize,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    blk_l: Vec<f32>,
    blk_r: Vec<f32>,
    t: usize,
}

impl StereoConvolver {
    pub fn new(ir_l: &[f32], ir_r: &[f32]) -> Self {
        let len = ir_l.len().max(ir_r.len());
        let head_len = len.min(HEAD_TAPS);
        let head = Upols::new(
            &ir_l[..head_len.min(ir_l.len())],
            &ir_r[..head_len.min(ir_r.len())],
            HEAD_BLOCK,
        );
        let tail = (len > HEAD_TAPS).then(|| {
            let tl = ir_l.get(HEAD_TAPS..).unwrap_or(&[]);
            let tr = ir_r.get(HEAD_TAPS..).unwrap_or(&[]);
            Upols::new(tl, tr, TAIL_BLOCK)
        });
        Self {
            head,
            tail,
            head_l: vec![0.0; HEAD_BLOCK],
            head_r: vec![0.0; HEAD_BLOCK],
            tail_l: vec![0.0; TAIL_BLOCK],
            tail_r: vec![0.0; TAIL_BLOCK],
            head_fill: 0,
            tail_fill: 0,
            out_l: vec![0.0; RING],
            out_r: vec![0.0; RING],
            blk_l: vec![0.0; TAIL_BLOCK],
            blk_r: vec![0.0; TAIL_BLOCK],
            t: 0,
        }
    }

    /// Latency in samples.
    pub const fn latency() -> usize {
        HEAD_BLOCK
    }

    pub fn reset(&mut self) {
        self.head.reset();
        if let Some(t) = &mut self.tail {
            t.reset();
        }
        self.head_fill = 0;
        self.tail_fill = 0;
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
    }

    #[inline]
    pub fn process(&mut self, xl: f32, xr: f32) -> (f32, f32) {
        let t = self.t;
        self.head_l[self.head_fill] = xl;
        self.head_r[self.head_fill] = xr;
        self.head_fill += 1;
        if self.head_fill == HEAD_BLOCK {
            self.head_fill = 0;
            let (bl, br) = (&mut self.blk_l[..HEAD_BLOCK], &mut self.blk_r[..HEAD_BLOCK]);
            bl.fill(0.0);
            br.fill(0.0);
            self.head.process(&self.head_l, &self.head_r, bl, br);
            let start = t + 1 - HEAD_BLOCK;
            for i in 0..HEAD_BLOCK {
                let idx = (start + i) & (RING - 1);
                self.out_l[idx] += bl[i];
                self.out_r[idx] += br[i];
            }
        }
        if let Some(tail) = &mut self.tail {
            self.tail_l[self.tail_fill] = xl;
            self.tail_r[self.tail_fill] = xr;
            self.tail_fill += 1;
            if self.tail_fill == TAIL_BLOCK {
                self.tail_fill = 0;
                self.blk_l.fill(0.0);
                self.blk_r.fill(0.0);
                tail.process(&self.tail_l, &self.tail_r, &mut self.blk_l, &mut self.blk_r);
                let start = t + 1 - TAIL_BLOCK + HEAD_TAPS;
                for i in 0..TAIL_BLOCK {
                    let idx = (start + i) & (RING - 1);
                    self.out_l[idx] += self.blk_l[i];
                    self.out_r[idx] += self.blk_r[i];
                }
            }
        }
        self.t = t.wrapping_add(1);
        let idx = t.wrapping_sub(HEAD_BLOCK) & (RING - 1);
        let y = (self.out_l[idx], self.out_r[idx]);
        self.out_l[idx] = 0.0;
        self.out_r[idx] = 0.0;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_direct_convolution() {
        let mut seed = 12345u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let ir_l: Vec<f32> = (0..3000).map(|_| rnd()).collect();
        let ir_r: Vec<f32> = (0..2500).map(|_| rnd()).collect();
        let xl: Vec<f32> = (0..6000).map(|_| rnd()).collect();
        let xr: Vec<f32> = (0..6000).map(|_| rnd()).collect();
        let mut conv = StereoConvolver::new(&ir_l, &ir_r);
        let lat = StereoConvolver::latency();
        let mut max_err = 0.0_f32;
        for t in 0..xl.len() {
            let (yl, yr) = conv.process(xl[t], xr[t]);
            if t >= lat {
                let n = t - lat;
                let dl: f32 = (0..=n.min(ir_l.len() - 1))
                    .map(|k| ir_l[k] * xl[n - k])
                    .sum();
                let dr: f32 = (0..=n.min(ir_r.len() - 1))
                    .map(|k| ir_r[k] * xr[n - k])
                    .sum();
                max_err = max_err.max((yl - dl).abs()).max((yr - dr).abs());
            }
        }
        assert!(max_err < 2e-3, "max error {max_err}");
    }
}
