//! Low-latency stereo convolution with long impulse responses.
//!
//! Up to three uniformly partitioned overlap-save stages: a 64-sample head stage covers
//! the first 1024 taps (64 samples of latency, ~1.5 ms), a 1024-sample stage the taps up
//! to 16384, and for long responses (rooms, soundboards) an 8192-sample stage the rest.
//! Longer blocks make each tap far cheaper; the long stages' work (transforms and
//! spectral products) is spread evenly over their block period, so no single audio
//! callback carries it. Left and right are packed into the real and imaginary parts of
//! one complex FFT, so both channels cost a single transform per block.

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
    /// `conj(Z[n−k])` of every delay-line spectrum, so the products run element-wise.
    fdl_cre: Vec<f32>,
    fdl_cim: Vec<f32>,
    fdl_pos: usize,
    in_re: Vec<f32>,
    in_im: Vec<f32>,
    acc_re: Vec<f32>,
    acc_im: Vec<f32>,
    out_re: Vec<f32>,
    out_im: Vec<f32>,
    /// Next partition of the coming block still to be accumulated.
    next_p: usize,
    /// Progress of the spread-out (background) schedule; `None` when idle.
    job: Option<usize>,
}

/// Bins per spectral-product job of the background schedule.
const ACC_CHUNK: usize = 4096;

impl Upols {
    /// A 2×2 filter matrix on a packed stereo signal: `out_l = ll∗in_l + rl∗in_r`,
    /// `out_r = lr∗in_l + rr∗in_r`. With `z = in_l + i·in_r`, that is the widely linear
    /// filter `y = a∗z + b∗conj(z)` with `a = (ll+rr)/2 + i(lr−rl)/2` and
    /// `b = (ll−rr)/2 + i(lr+rl)/2`, so all four paths cost one complex convolution.
    fn new(irs: [&[f32]; 4], b: usize) -> Self {
        let [ll, rl, lr, rr] = irs;
        let n = 2 * b;
        let fft = Fft::new(n);
        let len = irs.iter().map(|v| v.len()).max().unwrap_or(0).max(1);
        let parts = len.div_ceil(b);
        let mut a_re = vec![0.0; parts * n];
        let mut a_im = vec![0.0; parts * n];
        let mut b_re = vec![0.0; parts * n];
        let mut b_im = vec![0.0; parts * n];
        let (mut ar, mut ai) = (vec![0.0; n], vec![0.0; n]);
        let (mut br, mut bi) = (vec![0.0; n], vec![0.0; n]);
        let tap = |v: &[f32], i: usize| v.get(i).copied().unwrap_or(0.0);
        for p in 0..parts {
            for v in [&mut ar, &mut ai, &mut br, &mut bi] {
                v.fill(0.0);
            }
            for i in 0..b {
                let j = p * b + i;
                let (vll, vrl, vlr, vrr) = (tap(ll, j), tap(rl, j), tap(lr, j), tap(rr, j));
                ar[i] = 0.5 * (vll + vrr);
                ai[i] = 0.5 * (vlr - vrl);
                br[i] = 0.5 * (vll - vrr);
                bi[i] = 0.5 * (vlr + vrl);
            }
            fft.forward(&mut ar, &mut ai);
            fft.forward(&mut br, &mut bi);
            let o = p * n;
            a_re[o..o + n].copy_from_slice(&ar);
            a_im[o..o + n].copy_from_slice(&ai);
            b_re[o..o + n].copy_from_slice(&br);
            b_im[o..o + n].copy_from_slice(&bi);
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
            fdl_cre: vec![0.0; parts * n],
            fdl_cim: vec![0.0; parts * n],
            fdl_pos: 0,
            in_re: vec![0.0; n],
            in_im: vec![0.0; n],
            acc_re: vec![0.0; n],
            acc_im: vec![0.0; n],
            out_re: vec![0.0; n],
            out_im: vec![0.0; n],
            next_p: 1,
            job: None,
        }
    }

    fn reset(&mut self) {
        for v in self
            .fdl_re
            .iter_mut()
            .chain(self.fdl_im.iter_mut())
            .chain(self.fdl_cre.iter_mut())
            .chain(self.fdl_cim.iter_mut())
            .chain(self.in_re.iter_mut())
            .chain(self.in_im.iter_mut())
            .chain(self.acc_re.iter_mut())
            .chain(self.acc_im.iter_mut())
        {
            *v = 0.0;
        }
        self.next_p = 1;
        self.job = None;
    }

    /// Accumulates the contribution of partition `p` (≥ 1) to the *next* block's output.
    /// Only blocks already in the delay line are involved, so this work can be spread over
    /// the time until that block is due.
    fn accumulate(&mut self, p: usize, slot: usize) {
        self.accumulate_bins(p, slot, 0, self.n);
    }

    fn accumulate_bins(&mut self, p: usize, slot: usize, k0: usize, k1: usize) {
        let n = self.n;
        let (s0, s1) = (slot * n + k0, slot * n + k1);
        let (p0, p1) = (p * n + k0, p * n + k1);
        let len = k1 - k0;
        let zr = &self.fdl_re[s0..s1];
        let zi = &self.fdl_im[s0..s1];
        let cr = &self.fdl_cre[s0..s1];
        let ci = &self.fdl_cim[s0..s1];
        let (ar, ai) = (&self.a_re[p0..p1], &self.a_im[p0..p1]);
        let (br, bi) = (&self.b_re[p0..p1], &self.b_im[p0..p1]);
        let acc_re = &mut self.acc_re[k0..k1];
        let acc_im = &mut self.acc_im[k0..k1];
        // Equal lengths let the compiler drop bounds checks and vectorise.
        let (zr, zi, cr, ci) = (&zr[..len], &zi[..len], &cr[..len], &ci[..len]);
        let (ar, ai, br, bi) = (&ar[..len], &ai[..len], &br[..len], &bi[..len]);
        let (acc_re, acc_im) = (&mut acc_re[..len], &mut acc_im[..len]);
        for k in 0..len {
            acc_re[k] += ar[k] * zr[k] - ai[k] * zi[k] + br[k] * cr[k] - bi[k] * ci[k];
            acc_im[k] += ar[k] * zi[k] + ai[k] * zr[k] + br[k] * ci[k] + bi[k] * cr[k];
        }
    }

    /// Fills the mirrored conjugate of delay-line slot `slot` after its transform.
    fn mirror(&mut self, slot: usize) {
        let n = self.n;
        let o = slot * n;
        for k in 0..n {
            let m = (n - k) & (n - 1);
            self.fdl_cre[o + k] = self.fdl_re[o + m];
            self.fdl_cim[o + k] = -self.fdl_im[o + m];
        }
    }

    /// Does up to `max_parts` partitions of the next block's accumulation in advance.
    fn work(&mut self, max_parts: usize) {
        let end = (self.next_p + max_parts).min(self.parts);
        while self.next_p < end {
            let p = self.next_p;
            // The next block will sit one slot earlier in the delay line.
            let slot = (self.fdl_pos + p - 1) % self.parts;
            self.accumulate(p, slot);
            self.next_p += 1;
        }
    }

    /// Starts the background schedule for a new input block (see `step`).
    fn begin(&mut self, in_l: &[f32], in_r: &[f32]) {
        let (b, n) = (self.b, self.n);
        self.in_re.copy_within(b..n, 0);
        self.in_im.copy_within(b..n, 0);
        self.in_re[b..].copy_from_slice(&in_l[..b]);
        self.in_im[b..].copy_from_slice(&in_r[..b]);
        self.fdl_pos = (self.fdl_pos + self.parts - 1) % self.parts;
        let o = self.fdl_pos * n;
        self.fdl_re[o..o + n].copy_from_slice(&self.in_re);
        self.fdl_im[o..o + n].copy_from_slice(&self.in_im);
        self.acc_re.fill(0.0);
        self.acc_im.fill(0.0);
        self.job = Some(0);
    }

    /// Jobs in one block's background schedule.
    fn jobs(&self) -> usize {
        2 * self.fft.steps() + self.parts * self.n.div_ceil(ACC_CHUNK)
    }

    /// Runs the next job of the background schedule: forward transform of the new block,
    /// spectral products with every partition, inverse transform. Returns true when the
    /// block's output is ready in `out_re`/`out_im` (second half).
    fn step(&mut self) -> bool {
        let Some(job) = self.job else {
            return false;
        };
        let n = self.n;
        let steps = self.fft.steps();
        let chunks = n.div_ceil(ACC_CHUNK);
        let acc_jobs = self.parts * chunks;
        if job < steps {
            let o = self.fdl_pos * n;
            let (zr, zi) = (&mut self.fdl_re[o..o + n], &mut self.fdl_im[o..o + n]);
            self.fft.step(zr, zi, 1.0, job);
            if job + 1 == steps {
                self.mirror(self.fdl_pos);
            }
        } else if job < steps + acc_jobs {
            let j = job - steps;
            let (p, c) = (j / chunks, j % chunks);
            let slot = (self.fdl_pos + p) % self.parts;
            self.accumulate_bins(p, slot, c * ACC_CHUNK, ((c + 1) * ACC_CHUNK).min(n));
            if j + 1 == acc_jobs {
                self.out_re.copy_from_slice(&self.acc_re);
                self.out_im.copy_from_slice(&self.acc_im);
            }
        } else {
            let s = job - steps - acc_jobs;
            self.fft.step(&mut self.out_re, &mut self.out_im, -1.0, s);
            if s + 1 == steps {
                let k = 1.0 / n as f32;
                for v in self.out_re[self.b..]
                    .iter_mut()
                    .chain(self.out_im[self.b..].iter_mut())
                {
                    *v *= k;
                }
                self.job = None;
                return true;
            }
        }
        self.job = Some(job + 1);
        false
    }

    /// Filters one block of `b` samples per channel; results are *added* to `out_*`.
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let (b, n) = (self.b, self.n);
        // Finish whatever older-partition work has not been spread out yet.
        self.work(self.parts);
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
        self.mirror(self.fdl_pos);
        self.accumulate(0, self.fdl_pos);
        self.out_re.copy_from_slice(&self.acc_re);
        self.out_im.copy_from_slice(&self.acc_im);
        self.acc_re.fill(0.0);
        self.acc_im.fill(0.0);
        self.next_p = 1;
        self.fft.inverse(&mut self.out_re, &mut self.out_im);
        for i in 0..b {
            out_l[i] += self.out_re[b + i];
            out_r[i] += self.out_im[b + i];
        }
    }
}

const HEAD_BLOCK: usize = 64;
const TAIL_BLOCK: usize = 1024;
/// Taps handled by the head stage; the tail stage starts here (must be ≥ `TAIL_BLOCK`).
const HEAD_TAPS: usize = 1024;
/// Block of the far stage, used for responses longer than `FAR_MIN_LEN`.
const FAR_BLOCK: usize = 8192;
/// Taps handled before the far stage starts. One block of slack (`FAR_TAPS − FAR_BLOCK`)
/// gives its spread-out schedule a whole block period to finish.
const FAR_TAPS: usize = 2 * FAR_BLOCK;
/// Below this the far stage's transforms cost more than the taps it saves.
const FAR_MIN_LEN: usize = FAR_TAPS + 4 * FAR_BLOCK;

/// Sample-by-sample stereo convolver with `HEAD_BLOCK` samples of latency.
pub struct StereoConvolver {
    head: Upols,
    tail: Option<Upols>,
    far: Option<Upols>,
    far_l: Vec<f32>,
    far_r: Vec<f32>,
    far_fill: usize,
    /// Ring position where the far stage's pending block output belongs.
    far_start: usize,
    far_jobs_per_step: usize,
    ring_mask: usize,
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
    tail_step: usize,
}

impl StereoConvolver {
    /// Left input through `ir_l` to the left output, right through `ir_r` to the right.
    pub fn new(ir_l: &[f32], ir_r: &[f32]) -> Self {
        Self::matrix(ir_l, &[], &[], ir_r)
    }

    /// Full stereo matrix: `out_l = ll∗in_l + rl∗in_r`, `out_r = lr∗in_l + rr∗in_r`,
    /// at the cost of a single stereo convolver.
    pub fn matrix(ll: &[f32], rl: &[f32], lr: &[f32], rr: &[f32]) -> Self {
        let irs = [ll, rl, lr, rr];
        let len = irs.iter().map(|v| v.len()).max().unwrap_or(0);
        let head_len = len.min(HEAD_TAPS);
        let cut = |a: usize, b: usize| -> [Vec<f32>; 4] {
            irs.map(|ir| {
                ir.get(a.min(ir.len())..b.min(ir.len()))
                    .unwrap_or(&[])
                    .to_vec()
            })
        };
        let stage = |a: usize, b: usize, block: usize| {
            let v = cut(a, b);
            Upols::new([&v[0], &v[1], &v[2], &v[3]], block)
        };
        let head = stage(0, head_len, HEAD_BLOCK);
        let tail_end = if len >= FAR_MIN_LEN { FAR_TAPS } else { len };
        let tail = (len > HEAD_TAPS).then(|| stage(HEAD_TAPS, tail_end, TAIL_BLOCK));
        let far = (len >= FAR_MIN_LEN).then(|| stage(FAR_TAPS, len, FAR_BLOCK));
        let tail_step = tail
            .as_ref()
            .map_or(1, |t| t.parts.div_ceil(TAIL_BLOCK / HEAD_BLOCK - 1).max(1));
        let far_jobs_per_step = far
            .as_ref()
            .map_or(1, |f| f.jobs().div_ceil(FAR_BLOCK / HEAD_BLOCK - 1));
        let ring = if far.is_some() {
            4 * FAR_BLOCK
        } else {
            4 * TAIL_BLOCK
        };
        Self {
            head,
            tail,
            far,
            far_l: vec![0.0; FAR_BLOCK],
            far_r: vec![0.0; FAR_BLOCK],
            far_fill: 0,
            far_start: 0,
            far_jobs_per_step,
            ring_mask: ring - 1,
            head_l: vec![0.0; HEAD_BLOCK],
            head_r: vec![0.0; HEAD_BLOCK],
            tail_l: vec![0.0; TAIL_BLOCK],
            tail_r: vec![0.0; TAIL_BLOCK],
            head_fill: 0,
            tail_fill: 0,
            out_l: vec![0.0; ring],
            out_r: vec![0.0; ring],
            blk_l: vec![0.0; TAIL_BLOCK],
            blk_r: vec![0.0; TAIL_BLOCK],
            t: 0,
            tail_step,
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
        if let Some(f) = &mut self.far {
            f.reset();
        }
        self.far_fill = 0;
        self.head_fill = 0;
        self.tail_fill = 0;
        self.far_start = 0;
        self.t = 0;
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
            let start = t.wrapping_add(1).wrapping_sub(HEAD_BLOCK);
            for i in 0..HEAD_BLOCK {
                let idx = start.wrapping_add(i) & self.ring_mask;
                self.out_l[idx] += bl[i];
                self.out_r[idx] += br[i];
            }
            // Spread the tail stage's long accumulation evenly over its block period so
            // no single audio callback carries the whole cost.
            if let Some(tail) = &mut self.tail {
                tail.work(self.tail_step);
            }
            for _ in 0..self.far_jobs_per_step {
                self.far_step();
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
                let start = t
                    .wrapping_add(1)
                    .wrapping_sub(TAIL_BLOCK)
                    .wrapping_add(HEAD_TAPS);
                for i in 0..TAIL_BLOCK {
                    let idx = start.wrapping_add(i) & self.ring_mask;
                    self.out_l[idx] += self.blk_l[i];
                    self.out_r[idx] += self.blk_r[i];
                }
            }
        }
        if self.far.is_some() {
            self.far_l[self.far_fill] = xl;
            self.far_r[self.far_fill] = xr;
            self.far_fill += 1;
            if self.far_fill == FAR_BLOCK {
                self.far_fill = 0;
                // Normally already finished: the schedule has a whole block period.
                while self.far.as_ref().is_some_and(|f| f.job.is_some()) {
                    self.far_step();
                }
                if let Some(far) = &mut self.far {
                    far.begin(&self.far_l, &self.far_r);
                }
                self.far_start = t
                    .wrapping_add(1)
                    .wrapping_sub(FAR_BLOCK)
                    .wrapping_add(FAR_TAPS);
            }
        }
        self.t = t.wrapping_add(1);
        let idx = t.wrapping_sub(HEAD_BLOCK) & self.ring_mask;
        let y = (self.out_l[idx], self.out_r[idx]);
        self.out_l[idx] = 0.0;
        self.out_r[idx] = 0.0;
        y
    }
}

impl StereoConvolver {
    /// Advances the far stage's background schedule by one job; when its block is done,
    /// adds the output to the ring where it belongs.
    fn far_step(&mut self) {
        let Some(far) = &mut self.far else { return };
        if far.step() {
            let b = far.b;
            for i in 0..b {
                let idx = (self.far_start + i) & self.ring_mask;
                self.out_l[idx] += far.out_re[b + i];
                self.out_r[idx] += far.out_im[b + i];
            }
        }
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
        let ir_l: Vec<f32> = (0..9000).map(|_| rnd()).collect();
        let ir_r: Vec<f32> = (0..2500).map(|_| rnd()).collect();
        let xl: Vec<f32> = (0..12000).map(|_| rnd()).collect();
        let xr: Vec<f32> = (0..12000).map(|_| rnd()).collect();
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

    #[test]
    fn matrix_mixes_both_inputs_into_both_outputs() {
        let mut seed = 99u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let irs: Vec<Vec<f32>> = [3000usize, 1500, 2600, 400]
            .iter()
            .map(|&n| (0..n).map(|_| rnd()).collect())
            .collect();
        let n = 5000;
        let xl: Vec<f32> = (0..n).map(|_| rnd()).collect();
        let xr: Vec<f32> = (0..n).map(|_| rnd()).collect();
        let mut conv = StereoConvolver::matrix(&irs[0], &irs[1], &irs[2], &irs[3]);
        let lat = StereoConvolver::latency();
        let fir = |h: &[f32], x: &[f32], t: usize| -> f32 {
            (0..=t.min(h.len() - 1)).map(|k| h[k] * x[t - k]).sum()
        };
        let mut max_err = 0.0_f32;
        for t in 0..n {
            let (yl, yr) = conv.process(xl[t], xr[t]);
            if t >= lat {
                let m = t - lat;
                let dl = fir(&irs[0], &xl, m) + fir(&irs[1], &xr, m);
                let dr = fir(&irs[2], &xl, m) + fir(&irs[3], &xr, m);
                max_err = max_err.max((yl - dl).abs()).max((yr - dr).abs());
            }
        }
        assert!(max_err < 2e-3, "max error {max_err}");
    }

    #[test]
    fn long_responses_use_the_far_stage_correctly() {
        let mut seed = 777u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        // Sparse taps spread over every stage, so direct convolution stays cheap.
        let len = 52_000;
        let mut taps_l: Vec<(usize, f32)> = (0..300)
            .map(|_| (((rnd() + 0.5) * len as f32) as usize % len, rnd()))
            .collect();
        taps_l.push((len - 1, 0.7));
        taps_l.push((FAR_TAPS, -0.6));
        taps_l.push((FAR_TAPS - 1, 0.5));
        let taps_r: Vec<(usize, f32)> = (0..300)
            .map(|_| (((rnd() + 0.5) * 30_000.0) as usize, rnd()))
            .collect();
        let mut ir_l = vec![0.0; len];
        let mut ir_r = vec![0.0; 30_000];
        for &(i, v) in &taps_l {
            ir_l[i] += v;
        }
        for &(i, v) in &taps_r {
            ir_r[i] += v;
        }
        let n = 70_000;
        let xl: Vec<f32> = (0..n).map(|_| rnd()).collect();
        let xr: Vec<f32> = (0..n).map(|_| rnd()).collect();
        let mut conv = StereoConvolver::new(&ir_l, &ir_r);
        assert!(conv.far.is_some());
        let lat = StereoConvolver::latency();
        let direct = |taps: &[(usize, f32)], x: &[f32], t: usize| -> f32 {
            taps.iter()
                .filter(|&&(i, _)| i <= t)
                .map(|&(i, v)| v * x[t - i])
                .sum()
        };
        let mut max_err = 0.0_f32;
        for t in 0..n {
            let (yl, yr) = conv.process(xl[t], xr[t]);
            if t >= lat {
                let m = t - lat;
                max_err = max_err
                    .max((yl - direct(&taps_l, &xl, m)).abs())
                    .max((yr - direct(&taps_r, &xr, m)).abs());
            }
        }
        assert!(max_err < 2e-3, "max error {max_err}");
    }
}
