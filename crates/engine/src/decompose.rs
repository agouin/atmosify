//! Sum-preserving DSP decomposition (DESIGN §8.1–8.3, Phase 1: no neural stems).
//!
//! One STFT pass splits the stereo mix into stereo layers whose sum is the input exactly:
//!
//! - `low`: < ~120 Hz. Never moves.
//! - `amb`: ambience, by primary–ambient extraction. The ambient power per bin is the smaller
//!   eigenvalue of the smoothed 2×2 covariance (PCA-PAE), with in-phase-only correlation, so
//!   hard-panned sources stay direct and anti-phase content goes to ambience (never collapsed).
//! - `d0..d{K-1}`: direct sound split into K pan-index slices (left → right) with raised-cosine
//!   masks that sum to one. Each slice is placed as an object pair (azimuth warp).
//! - `air0..`: the > 8 kHz part of each direct slice (lifted by *Height air*).
//! - `direct`: Σ slices (derived, for Mirror); `orig`: the input (A/B, Classic Matrix).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use atmosify_dsp::stft::{self, Complex32, SpectralProcessor, Spectra, StftConfig};

use crate::ingest::Stereo;
use crate::progress::Progress;

pub const K_SLICES: usize = 7;
pub const LOW_HZ: f32 = 120.0;
pub const AIR_HZ: f32 = 8000.0;
/// Coherence below this is treated as estimator noise (independent channels, finite averaging).
const COH_FLOOR: f32 = 0.3;

/// A stereo layer.
#[derive(Clone, Debug, Default)]
pub struct Layer {
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl Layer {
    pub fn ch(&self, c: u8) -> &[f32] {
        if c == 0 { &self.l } else { &self.r }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LayerSet {
    pub rate: u32,
    pub len: usize,
    pub layers: BTreeMap<String, Arc<Layer>>,
}

impl LayerSet {
    pub fn get(&self, name: &str) -> Option<&Arc<Layer>> {
        self.layers.get(name)
    }
}

/// Slice centre on the panorama p ∈ [−1, 1] (−1 = hard left).
pub fn slice_center(k: usize) -> f32 {
    -1.0 + 2.0 * k as f32 / (K_SLICES - 1) as f32
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct Pae {
    hi: Vec<f32>,
    air: Vec<f32>,
    smooth_bins: usize,
    smooth_frames: usize,
}

/// Per context frame, per bin: frequency-smoothed |L|², |R|², max(0, Re L·R*).
struct Stats {
    ll: Vec<Vec<f32>>,
    rr: Vec<Vec<f32>>,
    lr: Vec<Vec<f32>>,
}

fn box_smooth(x: &[f32], r: usize, out: &mut Vec<f32>) {
    let n = x.len();
    out.clear();
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0f64);
    for v in x {
        prefix.push(prefix.last().unwrap() + *v as f64);
    }
    for i in 0..n {
        let a = i.saturating_sub(r);
        let b = (i + r + 1).min(n);
        out.push(((prefix[b] - prefix[a]) / (b - a) as f64) as f32);
    }
}

// Output indices.
const O_LOW: usize = 0;
const O_AMB: usize = 2;
const fn o_main(k: usize) -> usize {
    4 + 4 * k
}
const fn o_air(k: usize) -> usize {
    4 + 4 * k + 2
}
const N_OUT: usize = 4 + 4 * K_SLICES;

impl SpectralProcessor for Pae {
    type Seg = Stats;

    fn n_outputs(&self) -> usize {
        N_OUT
    }

    fn margin(&self) -> usize {
        self.smooth_frames
    }

    fn prepare(&self, spec: &Spectra) -> Stats {
        let frames = spec[0].len();
        let mut st = Stats { ll: Vec::with_capacity(frames), rr: Vec::with_capacity(frames), lr: Vec::with_capacity(frames) };
        let mut tmp = Vec::new();
        for f in 0..frames {
            let (l, r) = (&spec[0][f], &spec[1][f]);
            let ll: Vec<f32> = l.iter().map(|c| c.norm_sqr()).collect();
            let rr: Vec<f32> = r.iter().map(|c| c.norm_sqr()).collect();
            let lr: Vec<f32> = l.iter().zip(r).map(|(a, b)| (a.re * b.re + a.im * b.im).max(0.0)).collect();
            for (src, dst) in [(ll, &mut st.ll), (rr, &mut st.rr), (lr, &mut st.lr)] {
                box_smooth(&src, self.smooth_bins, &mut tmp);
                dst.push(tmp.clone());
            }
        }
        st
    }

    fn frame(&self, st: &Stats, spec: &Spectra, f: usize, out: &mut [Vec<Complex32>]) {
        let frames = st.ll.len();
        let m = self.smooth_frames as isize;
        let bins = spec[0][f].len();
        // Triangular time weights over ±m frames (clipped at the song edges).
        let weights: Vec<(usize, f32)> = (-m..=m)
            .filter_map(|d| {
                let j = f as isize + d;
                (j >= 0 && (j as usize) < frames).then(|| (j as usize, (m + 1 - d.abs()) as f32))
            })
            .collect();
        let wsum: f32 = weights.iter().map(|w| w.1).sum();
        let spacing = 2.0 / (K_SLICES - 1) as f32;
        for b in 0..bins {
            let (mut ll, mut rr, mut lr) = (0f32, 0f32, 0f32);
            for &(j, w) in &weights {
                ll += st.ll[j][b] * w;
                rr += st.rr[j][b] * w;
                lr += st.lr[j][b] * w;
            }
            ll /= wsum;
            rr /= wsum;
            lr /= wsum;
            let eps = 1e-12;
            // Debias: with ~10 effective averages, independent channels still show |coherence|
            // ≈ 0.3. Treat that as the estimator's noise floor so ambience isn't under-read.
            let phi = (lr / (ll * rr + eps).sqrt()).clamp(0.0, 1.0);
            let phi = ((phi - COH_FLOOR) / (1.0 - COH_FLOOR)).max(0.0);
            let lr = phi * (ll * rr).sqrt();
            // Ambient power: smaller eigenvalue of [[ll, lr], [lr, rr]].
            let lam = 0.5 * ((ll + rr) - ((ll - rr).powi(2) + 4.0 * lr * lr).sqrt()).max(0.0);
            let al = (lam / (ll + eps)).clamp(0.0, 1.0);
            let ar = (lam / (rr + eps)).clamp(0.0, 1.0);
            // Pan of the direct part.
            let dl = (1.0 - al).powi(2) * ll;
            let dr = (1.0 - ar).powi(2) * rr;
            let p = if dl + dr <= eps { 0.0 } else { dr.sqrt().atan2(dl.sqrt()) / std::f32::consts::FRAC_PI_4 - 1.0 };
            let (xl, xr) = (spec[0][f][b], spec[1][f][b]);
            let hi = self.hi[b];
            let air = self.air[b];
            out[O_LOW][b] = xl * (1.0 - hi);
            out[O_LOW + 1][b] = xr * (1.0 - hi);
            out[O_AMB][b] = xl * (hi * al);
            out[O_AMB + 1][b] = xr * (hi * ar);
            let (gl, gr) = (hi * (1.0 - al), hi * (1.0 - ar));
            for k in 0..K_SLICES {
                let d = (p - slice_center(k)).abs() / spacing;
                let w = if d < 1.0 { (d * std::f32::consts::FRAC_PI_2).cos().powi(2) } else { 0.0 };
                let (ml, mr) = (gl * w, gr * w);
                out[o_main(k)][b] = xl * (ml * (1.0 - air));
                out[o_main(k) + 1][b] = xr * (mr * (1.0 - air));
                out[o_air(k)][b] = xl * (ml * air);
                out[o_air(k) + 1][b] = xr * (mr * air);
            }
        }
    }
}

/// Decompose `audio` into the Phase-1 layer set.
pub fn decompose(audio: &Stereo, progress: &Progress) -> Result<LayerSet> {
    progress.stage("Decomposing (ambience · direct slices · bands)");
    let cfg = StftConfig { n: 4096, hop: 1024 };
    let hz = cfg.bin_hz(audio.rate);
    let bins = cfg.bins();
    let pae = Pae {
        hi: (0..bins).map(|b| smoothstep(LOW_HZ * 0.8, LOW_HZ * 1.2, b as f32 * hz)).collect(),
        air: (0..bins).map(|b| smoothstep(AIR_HZ * 0.85, AIR_HZ * 1.15, b as f32 * hz)).collect(),
        smooth_bins: 2,
        smooth_frames: 3,
    };
    let outs = stft::process(cfg, &[&audio.l, &audio.r], &pae, &|f| progress.set(f), progress.cancel_flag())
        .ok_or(crate::progress::Cancelled)?;
    let mut outs: Vec<Option<Vec<f32>>> = outs.into_iter().map(Some).collect();
    let mut take = |i: usize| outs[i].take().unwrap();
    let mut layers = BTreeMap::new();
    let mut put = |name: String, l: Vec<f32>, r: Vec<f32>| {
        layers.insert(name, Arc::new(Layer { l, r }));
    };
    put("low".into(), take(O_LOW), take(O_LOW + 1));
    put("amb".into(), take(O_AMB), take(O_AMB + 1));
    let mut dl = vec![0f32; audio.len()];
    let mut dr = vec![0f32; audio.len()];
    for k in 0..K_SLICES {
        let (ml, mr, al, ar) = (take(o_main(k)), take(o_main(k) + 1), take(o_air(k)), take(o_air(k) + 1));
        for i in 0..audio.len() {
            dl[i] += ml[i] + al[i];
            dr[i] += mr[i] + ar[i];
        }
        put(format!("d{k}"), ml, mr);
        put(format!("air{k}"), al, ar);
    }
    put("direct".into(), dl, dr);
    put("orig".into(), audio.l.clone(), audio.r.clone());
    Ok(LayerSet { rate: audio.rate, len: audio.len(), layers })
}

/// The leaf layers that partition the input (Σ = input). Used by the null test.
pub fn partition_names() -> Vec<String> {
    let mut v = vec!["low".to_string(), "amb".to_string()];
    for k in 0..K_SLICES {
        v.push(format!("d{k}"));
        v.push(format!("air{k}"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_sum_to_the_input() {
        let rate = 48_000;
        let n = rate as usize * 2;
        let mut rng = atmosify_dsp::XorShift::new(3);
        let l: Vec<f32> = (0..n).map(|i| 0.3 * (i as f32 * 0.031).sin() + 0.05 * (rng.uniform() - 0.5)).collect();
        let r: Vec<f32> = (0..n).map(|i| 0.2 * (i as f32 * 0.031).sin() + 0.1 * (i as f32 * 0.4).cos() + 0.05 * (rng.uniform() - 0.5)).collect();
        let audio = Stereo { rate, l, r };
        let set = decompose(&audio, &Progress::default()).unwrap();
        let mut sl = vec![0f32; n];
        let mut sr = vec![0f32; n];
        for name in partition_names() {
            let layer = set.get(&name).unwrap();
            for i in 0..n {
                sl[i] += layer.l[i];
                sr[i] += layer.r[i];
            }
        }
        let err = (0..n).map(|i| (sl[i] - audio.l[i]).abs().max((sr[i] - audio.r[i]).abs())).fold(0f32, f32::max);
        // ≤ −100 dB re full scale
        assert!(err < 1e-5, "null error {err}");
    }
}
