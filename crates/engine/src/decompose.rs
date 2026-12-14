//! Sum-preserving DSP decomposition (DESIGN §8.1–8.3).
//!
//! One STFT pass splits a stereo signal into stereo layers whose sum is the input exactly. What
//! it splits off is configured by a [`SplitSpec`] (the Phase-1 mix split is [`SplitSpec::mix`];
//! Phase 2 runs one per neural stem, see `stems`):
//!
//! - `low`: < ~120 Hz. Never moves.
//! - `amb`: ambience, by primary–ambient extraction. The ambient power per bin is the smaller
//!   eigenvalue of the smoothed 2×2 covariance (PCA-PAE), with in-phase-only correlation, so
//!   hard-panned sources stay direct and anti-phase content goes to ambience (never collapsed).
//! - `d0..d{K-1}`: direct sound split into K pan-index slices (left → right) with raised-cosine
//!   masks that sum to one. Each slice is placed as an object pair (azimuth warp).
//! - `p0..`: (optional) the sustained, harmonic part of each slice (HPSS, Fitzgerald 2010:
//!   soft mask from time- vs frequency-median-filtered magnitudes): "pads", lifted separately.
//! - `air0..`: (optional) the band above `air_hz` of each slice (*Height air*; cymbals for drums).
//!
//! For the mix split the set also carries `direct` (Σ slices, for Mirror) and `orig` (the input:
//! A/B, Classic Matrix).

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
/// HPSS median half-widths: ±8 frames (≈ ±170 ms at hop 1024 / 48 kHz) and ±8 bins (≈ ±94 Hz).
const HPSS_FRAMES: usize = 8;
const HPSS_BINS: usize = 8;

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

/// Which stems a layer set was built from (Phase 2), so placement knows what exists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StemsInfo {
    pub model: String,
    /// Per stem: its name and how it was split.
    pub stems: Vec<SplitSpec>,
    /// Separation character the stems were blended at (0 clean … 1 consistent).
    pub character: f32,
}

#[derive(Clone, Debug, Default)]
pub struct LayerSet {
    pub rate: u32,
    pub len: usize,
    pub layers: BTreeMap<String, Arc<Layer>>,
    /// `Some` for a stem-based set.
    pub stems: Option<StemsInfo>,
}

impl LayerSet {
    pub fn get(&self, name: &str) -> Option<&Arc<Layer>> {
        self.layers.get(name)
    }

    /// The leaf layers that partition the input (Σ = input). Used by the null test.
    pub fn partition(&self) -> Vec<String> {
        match &self.stems {
            None => SplitSpec::mix().names(),
            Some(info) => {
                let mut v: Vec<String> = info.stems.iter().flat_map(|s| s.names()).collect();
                v.push("residual".into());
                v
            }
        }
    }
}

/// What a decomposition pass splits off (see the module docs).
#[derive(Clone, Debug, PartialEq)]
pub struct SplitSpec {
    /// Stem name ("" for the mix). Layer names are `{name}.{part}`, or bare for the mix.
    pub name: String,
    pub low: bool,
    pub amb: bool,
    /// Pan-index slices of the direct sound (≥ 1).
    pub slices: usize,
    pub air_hz: Option<f32>,
    pub harmonic: bool,
}

impl SplitSpec {
    /// The Phase-1 split of the whole mix.
    pub fn mix() -> SplitSpec {
        SplitSpec { name: String::new(), low: true, amb: true, slices: K_SLICES, air_hz: Some(AIR_HZ), harmonic: false }
    }

    pub fn layer(&self, part: &str) -> String {
        if self.name.is_empty() { part.to_string() } else { format!("{}.{part}", self.name) }
    }

    /// Leaf layer names, in output order.
    pub fn names(&self) -> Vec<String> {
        let mut v = vec![];
        if self.low {
            v.push(self.layer("low"));
        }
        if self.amb {
            v.push(self.layer("amb"));
        }
        for k in 0..self.slices {
            v.push(self.layer(&format!("d{k}")));
            if self.harmonic {
                v.push(self.layer(&format!("p{k}")));
            }
            if self.air_hz.is_some() {
                v.push(self.layer(&format!("air{k}")));
            }
        }
        v
    }

    fn n_out(&self) -> usize {
        2 * self.names().len()
    }
}

/// Slice centre on the panorama p ∈ [−1, 1] (−1 = hard left) for `k` of `n` slices.
pub fn slice_center_of(k: usize, n: usize) -> f32 {
    if n <= 1 { 0.0 } else { -1.0 + 2.0 * k as f32 / (n - 1) as f32 }
}

/// Slice centre for the Phase-1 mix split (K = 7).
pub fn slice_center(k: usize) -> f32 {
    slice_center_of(k, K_SLICES)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct Splitter {
    spec: SplitSpec,
    hi: Vec<f32>,
    air: Vec<f32>,
    smooth_bins: usize,
    smooth_frames: usize,
}

/// Per context frame, per bin: frequency-smoothed |L|², |R|², max(0, Re L·R*), and the HPSS
/// harmonic mask (when enabled).
struct Stats {
    ll: Vec<Vec<f32>>,
    rr: Vec<Vec<f32>>,
    lr: Vec<Vec<f32>>,
    harm: Vec<Vec<f32>>,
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

fn median(buf: &mut [f32]) -> f32 {
    let m = buf.len() / 2;
    *buf.select_nth_unstable_by(m, f32::total_cmp).1
}

/// Output slot indices for a spec.
struct Slots {
    low: Option<usize>,
    amb: Option<usize>,
    /// Per slice: (direct, harmonic, air).
    slice: Vec<(usize, Option<usize>, Option<usize>)>,
}

impl Slots {
    fn of(s: &SplitSpec) -> Slots {
        let mut i = 0;
        let mut take = |on: bool| -> Option<usize> {
            on.then(|| {
                let v = i;
                i += 2;
                v
            })
        };
        let low = take(s.low);
        let amb = take(s.amb);
        let slice = (0..s.slices).map(|_| (take(true).unwrap(), take(s.harmonic), take(s.air_hz.is_some()))).collect();
        Slots { low, amb, slice }
    }
}

impl SpectralProcessor for Splitter {
    type Seg = Stats;

    fn n_outputs(&self) -> usize {
        self.spec.n_out()
    }

    fn margin(&self) -> usize {
        if self.spec.harmonic { self.smooth_frames.max(HPSS_FRAMES) } else { self.smooth_frames }
    }

    fn prepare(&self, spec: &Spectra) -> Stats {
        let frames = spec[0].len();
        let mut st = Stats { ll: Vec::with_capacity(frames), rr: Vec::with_capacity(frames), lr: Vec::with_capacity(frames), harm: vec![] };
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
        if self.spec.harmonic {
            let bins = spec[0][0].len();
            let mag: Vec<Vec<f32>> = (0..frames).map(|f| (0..bins).map(|b| 0.5 * (spec[0][f][b].norm() + spec[1][f][b].norm())).collect()).collect();
            let mut buf = Vec::with_capacity(2 * HPSS_FRAMES.max(HPSS_BINS) + 1);
            st.harm = (0..frames)
                .map(|f| {
                    let (f0, f1) = (f.saturating_sub(HPSS_FRAMES), (f + HPSS_FRAMES + 1).min(frames));
                    (0..bins)
                        .map(|b| {
                            buf.clear();
                            buf.extend((f0..f1).map(|j| mag[j][b]));
                            let h = median(&mut buf);
                            let (b0, b1) = (b.saturating_sub(HPSS_BINS), (b + HPSS_BINS + 1).min(bins));
                            buf.clear();
                            buf.extend_from_slice(&mag[f][b0..b1]);
                            let p = median(&mut buf);
                            let (h2, p2) = (h * h, p * p);
                            if h2 + p2 <= 1e-20 { 0.5 } else { h2 / (h2 + p2) }
                        })
                        .collect()
                })
                .collect();
        }
        st
    }

    fn frame(&self, st: &Stats, spec: &Spectra, f: usize, out: &mut [Vec<Complex32>]) {
        let frames = st.ll.len();
        let m = self.smooth_frames as isize;
        let bins = spec[0][f].len();
        let sl = Slots::of(&self.spec);
        let k_n = self.spec.slices;
        // Triangular time weights over ±m frames (clipped at the song edges).
        let weights: Vec<(usize, f32)> = (-m..=m)
            .filter_map(|d| {
                let j = f as isize + d;
                (j >= 0 && (j as usize) < frames).then(|| (j as usize, (m + 1 - d.abs()) as f32))
            })
            .collect();
        let wsum: f32 = weights.iter().map(|w| w.1).sum();
        let spacing = if k_n > 1 { 2.0 / (k_n - 1) as f32 } else { 1.0 };
        for b in 0..bins {
            let (xl, xr) = (spec[0][f][b], spec[1][f][b]);
            let hi = if self.spec.low { self.hi[b] } else { 1.0 };
            let air = if self.spec.air_hz.is_some() { self.air[b] } else { 0.0 };
            let (al, ar, p) = if self.spec.amb || k_n > 1 {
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
                let (al, ar) = if self.spec.amb {
                    // Debias: with ~10 effective averages, independent channels still show
                    // |coherence| ≈ 0.3. Treat that as the estimator's noise floor.
                    let phi = (lr / (ll * rr + eps).sqrt()).clamp(0.0, 1.0);
                    let phi = ((phi - COH_FLOOR) / (1.0 - COH_FLOOR)).max(0.0);
                    let lr = phi * (ll * rr).sqrt();
                    // Ambient power: smaller eigenvalue of [[ll, lr], [lr, rr]].
                    let lam = 0.5 * ((ll + rr) - ((ll - rr).powi(2) + 4.0 * lr * lr).sqrt()).max(0.0);
                    ((lam / (ll + eps)).clamp(0.0, 1.0), (lam / (rr + eps)).clamp(0.0, 1.0))
                } else {
                    (0.0, 0.0)
                };
                // Pan of the direct part.
                let dl = (1.0 - al).powi(2) * ll;
                let dr = (1.0 - ar).powi(2) * rr;
                let p = if dl + dr <= eps { 0.0 } else { dr.sqrt().atan2(dl.sqrt()) / std::f32::consts::FRAC_PI_4 - 1.0 };
                (al, ar, p)
            } else {
                (0.0, 0.0, 0.0)
            };
            if let Some(o) = sl.low {
                out[o][b] = xl * (1.0 - hi);
                out[o + 1][b] = xr * (1.0 - hi);
            }
            if let Some(o) = sl.amb {
                out[o][b] = xl * (hi * al);
                out[o + 1][b] = xr * (hi * ar);
            }
            let h = if self.spec.harmonic { st.harm[f][b] } else { 0.0 };
            let (gl, gr) = (hi * (1.0 - al), hi * (1.0 - ar));
            for (k, &(od, oh, oa)) in sl.slice.iter().enumerate() {
                let w = if k_n == 1 {
                    1.0
                } else {
                    let d = (p - slice_center_of(k, k_n)).abs() / spacing;
                    if d < 1.0 { (d * std::f32::consts::FRAC_PI_2).cos().powi(2) } else { 0.0 }
                };
                let (ml, mr) = (gl * w * (1.0 - air), gr * w * (1.0 - air));
                out[od][b] = xl * (ml * (1.0 - h));
                out[od + 1][b] = xr * (mr * (1.0 - h));
                if let Some(o) = oh {
                    out[o][b] = xl * (ml * h);
                    out[o + 1][b] = xr * (mr * h);
                }
                if let Some(o) = oa {
                    out[o][b] = xl * (gl * w * air);
                    out[o + 1][b] = xr * (gr * w * air);
                }
            }
        }
    }
}

/// Split `audio` per `spec`. Returns `(name, layer)` in [`SplitSpec::names`] order.
pub fn split(audio: &Stereo, spec: &SplitSpec, progress: &Progress) -> Result<Vec<(String, Layer)>> {
    let cfg = StftConfig { n: 4096, hop: 1024 };
    let hz = cfg.bin_hz(audio.rate);
    let bins = cfg.bins();
    let air_hz = spec.air_hz.unwrap_or(AIR_HZ);
    let sp = Splitter {
        hi: (0..bins).map(|b| smoothstep(LOW_HZ * 0.8, LOW_HZ * 1.2, b as f32 * hz)).collect(),
        air: (0..bins).map(|b| smoothstep(air_hz * 0.85, air_hz * 1.15, b as f32 * hz)).collect(),
        spec: spec.clone(),
        smooth_bins: 2,
        smooth_frames: 3,
    };
    let outs = stft::process(cfg, &[&audio.l, &audio.r], &sp, &|f| progress.set(f), progress.cancel_flag()).ok_or(crate::progress::Cancelled)?;
    let mut it = outs.into_iter();
    Ok(spec.names().into_iter().map(|n| (n, Layer { l: it.next().unwrap(), r: it.next().unwrap() })).collect())
}

/// Decompose `audio` into the Phase-1 (DSP-only) layer set.
pub fn decompose(audio: &Stereo, progress: &Progress) -> Result<LayerSet> {
    progress.stage("Decomposing (ambience · direct slices · bands)");
    let parts = split(audio, &SplitSpec::mix(), progress)?;
    let mut layers = BTreeMap::new();
    let mut dl = vec![0f32; audio.len()];
    let mut dr = vec![0f32; audio.len()];
    for (name, layer) in parts {
        if name.starts_with('d') || name.starts_with("air") {
            dl.iter_mut().zip(&layer.l).for_each(|(a, b)| *a += b);
            dr.iter_mut().zip(&layer.r).for_each(|(a, b)| *a += b);
        }
        layers.insert(name, Arc::new(layer));
    }
    layers.insert("direct".into(), Arc::new(Layer { l: dl, r: dr }));
    layers.insert("orig".into(), Arc::new(Layer { l: audio.l.clone(), r: audio.r.clone() }));
    Ok(LayerSet { rate: audio.rate, len: audio.len(), layers, stems: None })
}

/// The leaf layers of the Phase-1 split (Σ = input).
pub fn partition_names() -> Vec<String> {
    SplitSpec::mix().names()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_audio() -> Stereo {
        let rate = 48_000;
        let n = rate as usize * 2;
        let mut rng = atmosify_dsp::XorShift::new(3);
        let l: Vec<f32> = (0..n).map(|i| 0.3 * (i as f32 * 0.031).sin() + 0.05 * (rng.uniform() - 0.5)).collect();
        let r: Vec<f32> = (0..n).map(|i| 0.2 * (i as f32 * 0.031).sin() + 0.1 * (i as f32 * 0.4).cos() + 0.05 * (rng.uniform() - 0.5)).collect();
        Stereo { rate, l, r }
    }

    fn null_err(audio: &Stereo, parts: &[(String, Layer)]) -> f32 {
        let n = audio.len();
        let mut sl = vec![0f32; n];
        let mut sr = vec![0f32; n];
        for (_, layer) in parts {
            for i in 0..n {
                sl[i] += layer.l[i];
                sr[i] += layer.r[i];
            }
        }
        (0..n).map(|i| (sl[i] - audio.l[i]).abs().max((sr[i] - audio.r[i]).abs())).fold(0f32, f32::max)
    }

    #[test]
    fn layers_sum_to_the_input() {
        let audio = test_audio();
        let set = decompose(&audio, &Progress::default()).unwrap();
        let parts: Vec<(String, Layer)> = partition_names().into_iter().map(|n| (n.clone(), (**set.get(&n).unwrap()).clone())).collect();
        // ≤ −100 dB re full scale
        let err = null_err(&audio, &parts);
        assert!(err < 1e-5, "null error {err}");
    }

    #[test]
    fn every_split_spec_sums_to_the_input() {
        let audio = test_audio();
        for spec in [
            SplitSpec { name: "vocals".into(), low: false, amb: true, slices: 3, air_hz: None, harmonic: false },
            SplitSpec { name: "drums".into(), low: true, amb: true, slices: 3, air_hz: Some(6000.0), harmonic: false },
            SplitSpec { name: "bass".into(), low: false, amb: false, slices: 1, air_hz: None, harmonic: false },
            SplitSpec { name: "other".into(), low: true, amb: true, slices: 5, air_hz: Some(8000.0), harmonic: true },
        ] {
            let parts = split(&audio, &spec, &Progress::default()).unwrap();
            assert_eq!(parts.len(), spec.names().len());
            let err = null_err(&audio, &parts);
            assert!(err < 1e-5, "{}: null error {err}", spec.name);
        }
    }

    #[test]
    fn hpss_separates_tone_from_clicks() {
        let rate = 48_000u32;
        let n = rate as usize * 2;
        let tone: Vec<f32> = (0..n).map(|i| 0.3 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin()).collect();
        let clicks: Vec<f32> = (0..n).map(|i| if i % 12_000 == 0 { 0.9 } else { 0.0 }).collect();
        let mix: Vec<f32> = tone.iter().zip(&clicks).map(|(a, b)| a + b).collect();
        let audio = Stereo { rate, l: mix.clone(), r: mix };
        let spec = SplitSpec { name: "x".into(), low: false, amb: false, slices: 1, air_hz: None, harmonic: true };
        let parts = split(&audio, &spec, &Progress::default()).unwrap();
        let (d, p) = (&parts[0].1, &parts[1].1);
        // The harmonic part carries most of the tone; the rest carries most of the clicks.
        let corr = |a: &[f32], b: &[f32]| atmosify_dsp::correlation(a, b);
        assert!(corr(&p.l, &tone) > 0.9, "harmonic≈tone {}", corr(&p.l, &tone));
        assert!(corr(&d.l, &clicks) > 0.5, "rest≈clicks {}", corr(&d.l, &clicks));
    }
}
