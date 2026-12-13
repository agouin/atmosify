//! ITU-R BS.1770-4 loudness (K-weighting, 400 ms blocks, absolute + relative gating) and
//! 4× oversampled true peak. Channels are processed in parallel.

use rayon::prelude::*;

use crate::biquad::Biquad;

fn k_weighting(fs: f64) -> [Biquad; 2] {
    // Pre-filter (head shelf) and RLB high-pass, as in libebur128 (exact at any rate).
    let f0 = 1681.974450955533;
    let g = 3.999843853973347;
    let q = 0.7071752369554196;
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let pre = Biquad::from_coeffs(
        [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
        [1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    );
    let f0 = 38.13547087602444;
    let q = 0.5003270373238773;
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let a0 = 1.0 + k / q + k * k;
    let rlb = Biquad::from_coeffs([1.0, -2.0, 1.0], [1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0]);
    [pre, rlb]
}

/// Per-channel weight G_i for a speaker at `azimuth_deg` (any sign) and elevation.
/// BS.1770-4: 1.41 for |az| in [60°, 120°] at ear level, 0 for LFE, else 1.
pub fn channel_weight(azimuth_deg: f32, elevation_deg: f32, lfe: bool) -> f32 {
    if lfe {
        0.0
    } else if elevation_deg.abs() < 30.0 && (60.0..=120.0).contains(&azimuth_deg.abs()) {
        1.41
    } else {
        1.0
    }
}

#[derive(Clone, Debug, Default)]
pub struct LoudnessReport {
    /// Integrated loudness (LUFS); −70 or lower means silence.
    pub integrated: f32,
    /// Loudness range (LU), from 3 s short-term blocks.
    pub lra: f32,
}

/// Integrated loudness and LRA of planar `chans` with weights `weights`.
pub fn measure(chans: &[&[f32]], weights: &[f32], rate: u32) -> LoudnessReport {
    let len = chans.first().map_or(0, |c| c.len());
    let sub = (rate as usize / 10).max(1); // 100 ms
    let n_sub = len / sub;
    if n_sub < 4 {
        return LoudnessReport { integrated: -120.0, lra: 0.0 };
    }
    // Weighted K-filtered energy per 100 ms sub-block, summed over channels.
    let per_ch: Vec<Vec<f64>> = chans
        .par_iter()
        .zip(weights.par_iter())
        .map(|(x, &w)| {
            if w == 0.0 {
                return vec![0.0; n_sub];
            }
            let [mut a, mut b] = k_weighting(rate as f64);
            let mut acc = vec![0.0f64; n_sub];
            for (i, &v) in x[..n_sub * sub].iter().enumerate() {
                let y = b.tick(a.tick(v as f64));
                acc[i / sub] += y * y;
            }
            acc.iter_mut().for_each(|e| *e *= w as f64 / sub as f64);
            acc
        })
        .collect();
    let sum_sub: Vec<f64> = (0..n_sub).map(|i| per_ch.iter().map(|c| c[i]).sum()).collect();
    let blocks = |len_sub: usize| -> Vec<f64> {
        (0..=n_sub.saturating_sub(len_sub)).map(|i| sum_sub[i..i + len_sub].iter().sum::<f64>() / len_sub as f64).collect()
    };
    let lufs = |z: f64| -0.691 + 10.0 * z.max(1e-30).log10();
    let gate = |zs: &[f64], rel_lu: f64| -> Vec<f64> {
        let abs: Vec<f64> = zs.iter().copied().filter(|&z| lufs(z) > -70.0).collect();
        if abs.is_empty() {
            return abs;
        }
        let mean = abs.iter().sum::<f64>() / abs.len() as f64;
        let thr = lufs(mean) + rel_lu;
        abs.into_iter().filter(|&z| lufs(z) > thr).collect()
    };
    let m = blocks(4);
    let g = gate(&m, -10.0);
    let integrated = if g.is_empty() { -120.0 } else { lufs(g.iter().sum::<f64>() / g.len() as f64) as f32 };
    let st = blocks(30.min(n_sub));
    let mut gs: Vec<f64> = gate(&st, -20.0).into_iter().map(lufs).collect();
    gs.sort_by(|a, b| a.total_cmp(b));
    let lra = if gs.len() < 2 {
        0.0
    } else {
        let q = |p: f64| gs[((gs.len() - 1) as f64 * p).round() as usize];
        (q(0.95) - q(0.10)) as f32
    };
    LoudnessReport { integrated, lra }
}

/// 4-phase, 12-tap polyphase interpolator (48-tap windowed sinc, as in BS.1770 Annex 2).
pub struct Oversampler {
    phases: [[f32; 12]; 4],
}

impl Default for Oversampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Oversampler {
    pub fn new() -> Self {
        let mut phases = [[0f32; 12]; 4];
        for (p, ph) in phases.iter_mut().enumerate() {
            // Interpolate at t + p/4 from x[t−5 ..= t+6]: Hann-windowed sinc over ±6 samples.
            let frac = p as f64 / 4.0;
            for (k, c) in ph.iter_mut().enumerate() {
                let u = k as f64 - 5.0 - frac;
                let x = std::f64::consts::PI * u;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                let w = if u.abs() < 6.0 { 0.5 + 0.5 * (std::f64::consts::PI * u / 6.0).cos() } else { 0.0 };
                *c = (sinc * w) as f32;
            }
            let s: f32 = ph.iter().sum();
            ph.iter_mut().for_each(|c| *c /= s);
        }
        Oversampler { phases }
    }

    /// Max |value| of the 4 interpolated points between `x[t]` and `x[t+1]` (incl. `x[t]`).
    #[inline]
    pub fn local_peak(&self, x: &[f32], t: usize) -> f32 {
        let mut m = x[t].abs();
        if t < 5 || t + 7 > x.len() {
            return m;
        }
        let w = &x[t - 5..t + 7];
        for ph in &self.phases {
            let v: f32 = ph.iter().zip(w).map(|(c, s)| c * s).sum();
            m = m.max(v.abs());
        }
        m
    }
}

/// True peak (linear) of one channel. Only samples within 6 dB of the sample peak are examined.
pub fn true_peak(x: &[f32]) -> f32 {
    let sp = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    if sp == 0.0 {
        return 0.0;
    }
    let os = Oversampler::new();
    let thr = sp * 0.5;
    let mut m = sp;
    for t in 0..x.len() {
        if x[t].abs() > thr || x.get(t + 1).is_some_and(|v| v.abs() > thr) {
            m = m.max(os.local_peak(x, t));
        }
    }
    m
}

/// True peak over channels (linear).
pub fn true_peak_multi(chans: &[&[f32]]) -> f32 {
    chans.par_iter().map(|c| true_peak(c)).reduce(|| 0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_1k_at_minus_20_dbfs_is_about_minus_23_lufs() {
        // A 1 kHz sine at −20 dBFS peak in one channel ≈ −23.0 LUFS (−20 − 3.01 + 0.691 − 0.691).
        let rate = 48_000;
        let x: Vec<f32> = (0..rate * 5).map(|i| 0.1 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / rate as f32).sin()).collect();
        let r = measure(&[&x], &[1.0], rate as u32);
        assert!((r.integrated + 23.0).abs() < 0.1, "{}", r.integrated);
    }

    #[test]
    fn true_peak_sees_intersample_overs() {
        // fs/4 sine at 45° phase: samples at ±0.707·A, true peak A.
        let x: Vec<f32> = (0..4800).map(|i| (std::f32::consts::FRAC_PI_2 * i as f32 + std::f32::consts::FRAC_PI_4).sin()).collect();
        let sp = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        let tp = true_peak(&x);
        assert!(sp < 0.72 && tp > 0.95, "sp {sp} tp {tp}");
    }
}
