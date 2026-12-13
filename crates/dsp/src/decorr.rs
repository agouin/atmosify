//! Velvet-noise decorrelator (Alary et al., DAFx 2017): a sparse FIR of ±1 impulses with an
//! exponentially decaying envelope. Applied only above ~200 Hz (DESIGN §12.2), so bass stays
//! coherent. Being FIR, it renders identically in independent chunks given enough history.

use crate::rng::XorShift;

#[derive(Clone, Debug)]
pub struct Velvet {
    /// (delay in samples, gain)
    pub taps: Vec<(usize, f32)>,
}

impl Velvet {
    /// `len_ms` long, `density` impulses per second, deterministic per `seed`.
    pub fn new(rate: u32, seed: u32, len_ms: f32, density: f32) -> Velvet {
        let mut rng = XorShift::new(0x9E37_79B9 ^ seed.wrapping_mul(0x85EB_CA6B).wrapping_add(1));
        let len = (len_ms * 1e-3 * rate as f32) as usize;
        let grid = (rate as f32 / density).max(2.0);
        let n = (len as f32 / grid) as usize;
        let mut taps = Vec::with_capacity(n);
        for k in 0..n {
            let pos = (k as f32 * grid + rng.uniform() * (grid - 1.0)) as usize;
            let sign = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
            // ~ −40 dB over the length.
            let env = (-4.6 * pos as f32 / len as f32).exp();
            taps.push((pos, sign * env));
        }
        let e: f32 = taps.iter().map(|(_, g)| g * g).sum::<f32>().sqrt().max(1e-9);
        for t in &mut taps {
            t.1 /= e;
        }
        Velvet { taps }
    }

    pub fn len(&self) -> usize {
        self.taps.last().map_or(0, |t| t.0 + 1)
    }

    pub fn is_empty(&self) -> bool {
        self.taps.is_empty()
    }

    /// y[i] = Σ g·x[i − d], reading history from `x` itself: `x` must hold `self.len()` samples
    /// of history before `start`. Writes `out.len()` samples starting at `start`.
    pub fn apply(&self, x: &[f32], start: usize, out: &mut [f32]) {
        out.fill(0.0);
        for &(d, g) in &self.taps {
            for (i, o) in out.iter_mut().enumerate() {
                let t = start + i;
                if t >= d {
                    *o += g * x[t - d];
                }
            }
        }
    }
}
