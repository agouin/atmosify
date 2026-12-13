//! COLA-checked STFT engine (DESIGN §12.2): √Hann analysis and synthesis windows, 75 % overlap,
//! processed in parallel segments with a context margin so processors can smooth statistics
//! over neighbouring frames (centered, no lag: this is offline processing).
//!
//! Linear processing (masks that sum to one) reconstructs the input exactly, up to float error:
//! the sum-preservation null test (§8.1) relies on this.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

pub use realfft::num_complex::Complex32;

#[derive(Clone, Copy, Debug)]
pub struct StftConfig {
    /// Frame length (power of two).
    pub n: usize,
    /// Hop; n/4 for 75 % overlap.
    pub hop: usize,
}

impl StftConfig {
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }
    pub fn bin_hz(&self, rate: u32) -> f32 {
        rate as f32 / self.n as f32
    }
}

/// Spectra of the context frames of one segment: `spec[channel][frame][bin]`.
pub type Spectra = [Vec<Vec<Complex32>>];

pub trait SpectralProcessor: Sync {
    /// Per-segment state computed from all context frames (e.g. smoothed cross-spectra).
    type Seg: Send;
    fn n_outputs(&self) -> usize;
    /// Context frames needed on each side of a segment.
    fn margin(&self) -> usize;
    fn prepare(&self, spec: &Spectra) -> Self::Seg;
    /// Fill `out[k]` (one spectrum per output) for context frame `f`.
    fn frame(&self, seg: &Self::Seg, spec: &Spectra, f: usize, out: &mut [Vec<Complex32>]);
}

fn sqrt_hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|k| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * k as f64 / n as f64).cos()).sqrt() as f32)
        .collect()
}

/// Overlap-add normalisation for analysis×synthesis window `w²` at this hop; asserts COLA.
fn cola_norm(w: &[f32], hop: usize) -> f32 {
    let n = w.len();
    let sum_at = |t: usize| -> f32 { (0..n / hop).map(|j| w[(t + j * hop) % n].powi(2)).sum() };
    let c = sum_at(0);
    for t in 1..hop {
        debug_assert!((sum_at(t) - c).abs() < 1e-4 * c, "window is not COLA at this hop");
    }
    c
}

struct Plans {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

/// Run `proc` over `input` channels (all the same length). Returns `n_outputs` signals of the
/// input length, or `None` if cancelled. `progress` receives 0..1.
pub fn process<P: SpectralProcessor>(
    cfg: StftConfig,
    input: &[&[f32]],
    proc: &P,
    progress: &(dyn Fn(f32) + Sync),
    cancel: &AtomicBool,
) -> Option<Vec<Vec<f32>>> {
    let (n, hop) = (cfg.n, cfg.hop);
    assert!(n.is_power_of_two() && n % hop == 0);
    let len = input.first().map_or(0, |c| c.len());
    let n_out = proc.n_outputs();
    let mut outputs = vec![vec![0f32; len]; n_out];
    if len == 0 {
        return Some(outputs);
    }
    let win = sqrt_hann(n);
    let norm = 1.0 / (cola_norm(&win, hop) * n as f32); // inverse FFT is unnormalised (×n)
    let mut planner = RealFftPlanner::<f32>::new();
    let plans = Plans { fwd: planner.plan_fft_forward(n), inv: planner.plan_fft_inverse(n) };
    let offset = (n - hop) as i64;
    let n_frames = ((len as i64 - 1 + offset) / hop as i64 + 1) as usize;
    let start_of = |j: usize| j as i64 * hop as i64 - offset;

    const SEG: usize = 32;
    let margin = proc.margin();
    let seg_starts: Vec<usize> = (0..n_frames).step_by(SEG).collect();
    let batch = (rayon::current_num_threads() * 2).max(2);
    let total = seg_starts.len();

    for (bi, chunk) in seg_starts.chunks(batch).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let parts: Vec<(i64, Vec<Vec<f32>>)> = chunk
            .par_iter()
            .map(|&j0| {
                let j1 = (j0 + SEG).min(n_frames);
                let c0 = j0.saturating_sub(margin);
                let c1 = (j1 + margin).min(n_frames);
                // Forward transforms of the context frames.
                let mut fbuf = plans.fwd.make_input_vec();
                let mut scratch = plans.fwd.make_scratch_vec();
                let spec: Vec<Vec<Vec<Complex32>>> = input
                    .iter()
                    .map(|x| {
                        (c0..c1)
                            .map(|j| {
                                let s = start_of(j);
                                for (k, v) in fbuf.iter_mut().enumerate() {
                                    let t = s + k as i64;
                                    *v = if t >= 0 && (t as usize) < len { x[t as usize] * win[k] } else { 0.0 };
                                }
                                let mut out = plans.fwd.make_output_vec();
                                plans.fwd.process_with_scratch(&mut fbuf, &mut out, &mut scratch).expect("fft");
                                out
                            })
                            .collect()
                    })
                    .collect();
                let seg = proc.prepare(&spec);
                let s0 = start_of(j0);
                let local_len = (j1 - j0 - 1) * hop + n;
                let mut local = vec![vec![0f32; local_len]; n_out];
                let mut outs = vec![vec![Complex32::new(0.0, 0.0); cfg.bins()]; n_out];
                let mut tbuf = plans.inv.make_output_vec();
                let mut iscratch = plans.inv.make_scratch_vec();
                for j in j0..j1 {
                    proc.frame(&seg, &spec, j - c0, &mut outs);
                    let base = (start_of(j) - s0) as usize;
                    for (k, o) in outs.iter_mut().enumerate() {
                        o[0].im = 0.0;
                        let last = o.len() - 1;
                        o[last].im = 0.0;
                        plans.inv.process_with_scratch(o, &mut tbuf, &mut iscratch).expect("ifft");
                        let dst = &mut local[k][base..base + n];
                        for ((d, &t), &w) in dst.iter_mut().zip(&tbuf).zip(&win) {
                            *d += t * w * norm;
                        }
                    }
                }
                (s0, local)
            })
            .collect();
        // Overlap-add the segments into the outputs (sequential; segments overlap by n − hop).
        for (s0, local) in parts {
            for (k, buf) in local.into_iter().enumerate() {
                for (i, v) in buf.into_iter().enumerate() {
                    let t = s0 + i as i64;
                    if t >= 0 && (t as usize) < len {
                        outputs[k][t as usize] += v;
                    }
                }
            }
        }
        progress(((bi + 1) * batch).min(total) as f32 / total as f32);
    }
    Some(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Identity;
    impl SpectralProcessor for Identity {
        type Seg = ();
        fn n_outputs(&self) -> usize {
            2
        }
        fn margin(&self) -> usize {
            2
        }
        fn prepare(&self, _: &Spectra) {}
        fn frame(&self, _: &(), spec: &Spectra, f: usize, out: &mut [Vec<Complex32>]) {
            // Split channel 0 into two halves by an arbitrary mask: they must sum back exactly.
            for (b, x) in spec[0][f].iter().enumerate() {
                let m = (b % 7) as f32 / 6.0;
                out[0][b] = *x * m;
                out[1][b] = *x * (1.0 - m);
            }
        }
    }

    #[test]
    fn masks_that_sum_to_one_reconstruct() {
        let len = 48_000 + 123;
        let x: Vec<f32> = (0..len).map(|i| ((i as f32 * 0.013).sin() + (i as f32 * 0.37).cos() * 0.3) * 0.5).collect();
        let cancel = AtomicBool::new(false);
        let out = process(StftConfig { n: 1024, hop: 256 }, &[&x], &Identity, &|_| {}, &cancel).unwrap();
        let err: f32 = x.iter().enumerate().map(|(i, v)| (out[0][i] + out[1][i] - v).abs()).fold(0.0, f32::max);
        assert!(err < 1e-5, "max err {err}");
    }
}
