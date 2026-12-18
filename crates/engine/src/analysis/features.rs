//! Frame features of the mix (DESIGN §7.1), computed once per song:
//!
//! - pass A (n = 2048, hop = 512, ≈ 94 fps at 48 kHz): SuperFlux-style onset strength (log
//!   mel-band magnitudes, positive difference against a band-max-filtered frame 2 hops back), the
//!   same restricted to < 150 Hz (kick/bass onsets), RMS, spectral centroid and flatness,
//!   13 MFCCs, stereo width (side/(mid + side) energy);
//! - pass B (n = 8192, hop = 2048, ≈ 23 fps): chroma (pitch-class energy 65 Hz – 4.2 kHz, split
//!   between the two nearest classes, L2-normalised).
//!
//! The mono mix is normalised to −20 dBFS RMS first so the log compression behaves the same for
//! quiet and loud masters; `rms_db` stays absolute (dBFS of the original).

use std::f32::consts::PI;

use rayon::prelude::*;
use realfft::RealFftPlanner;
use realfft::num_complex::Complex32;

use crate::ingest::Stereo;

pub const N_MFCC: usize = 13;
const N_BANDS: usize = 80;
const LOW_ONSET_HZ: f32 = 150.0;

#[derive(Clone, Debug, Default)]
pub struct Features {
    pub rate: u32,
    /// Hop of pass A (samples); frame `t` is centred on sample `t · hop`.
    pub hop: usize,
    pub onset: Vec<f32>,
    pub onset_low: Vec<f32>,
    pub rms_db: Vec<f32>,
    pub centroid: Vec<f32>,
    pub flatness: Vec<f32>,
    pub mfcc: Vec<[f32; N_MFCC]>,
    pub width: Vec<f32>,
    pub chroma_hop: usize,
    pub chroma: Vec<[f32; 12]>,
    pub duration_s: f64,
}

impl Features {
    pub fn fps(&self) -> f64 {
        self.rate as f64 / self.hop as f64
    }
    pub fn chroma_fps(&self) -> f64 {
        self.rate as f64 / self.chroma_hop as f64
    }
    pub fn frames(&self) -> usize {
        self.onset.len()
    }
    /// Frame index of time `t` (pass A), clamped.
    pub fn frame_at(&self, t: f64) -> usize {
        ((t * self.fps()).round().max(0.0) as usize).min(self.frames().saturating_sub(1))
    }
    pub fn time_of(&self, frame: f64) -> f64 {
        frame / self.fps()
    }
    pub fn chroma_at(&self, t: f64) -> usize {
        ((t * self.chroma_fps()).round().max(0.0) as usize).min(self.chroma.len().saturating_sub(1))
    }
}

fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|k| 0.5 - 0.5 * (2.0 * PI * k as f32 / n as f32).cos()).collect()
}

fn mel(f: f32) -> f32 {
    2595.0 * (1.0 + f / 700.0).log10()
}
fn mel_inv(m: f32) -> f32 {
    700.0 * (10f32.powf(m / 2595.0) - 1.0)
}

/// Triangular mel filters over `bins` FFT bins: (first bin, weights, centre Hz) per band.
fn mel_bank(n: usize, rate: u32, lo: f32, hi: f32, bands: usize) -> Vec<(usize, Vec<f32>, f32)> {
    let bin_hz = rate as f32 / n as f32;
    let (m0, m1) = (mel(lo), mel(hi.min(rate as f32 / 2.0 - bin_hz)));
    let edges: Vec<f32> = (0..bands + 2).map(|i| mel_inv(m0 + (m1 - m0) * i as f32 / (bands + 1) as f32)).collect();
    (0..bands)
        .map(|b| {
            let (f0, fc, f1) = (edges[b], edges[b + 1], edges[b + 2]);
            let k0 = (f0 / bin_hz).floor().max(0.0) as usize;
            let k1 = ((f1 / bin_hz).ceil() as usize).min(n / 2);
            let mut w: Vec<f32> = (k0..=k1)
                .map(|k| {
                    let f = k as f32 * bin_hz;
                    if f <= fc { ((f - f0) / (fc - f0).max(1e-3)).max(0.0) } else { ((f1 - f) / (f1 - fc).max(1e-3)).max(0.0) }
                })
                .collect();
            // Narrow low bands can fall between bins: give them the nearest bin.
            if w.iter().all(|x| *x <= 0.0) {
                w = vec![0.0; k1 - k0 + 1];
                let kc = ((fc / bin_hz).round() as usize).clamp(k0, k1);
                w[kc - k0] = 1.0;
            }
            (k0, w, fc)
        })
        .collect()
}

/// Windowed frame of `x` centred on `c` (zero outside).
fn frame_into(x: &[f32], c: usize, win: &[f32], out: &mut [f32]) {
    let n = win.len();
    let start = c as isize - (n / 2) as isize;
    for (k, o) in out.iter_mut().enumerate() {
        let i = start + k as isize;
        *o = if i >= 0 && (i as usize) < x.len() { x[i as usize] * win[k] } else { 0.0 };
    }
}

struct FrameA {
    logband: [f32; N_BANDS],
    rms_db: f32,
    centroid: f32,
    flatness: f32,
    mfcc: [f32; N_MFCC],
    width: f32,
}

pub fn compute(audio: &Stereo) -> Features {
    let rate = audio.rate;
    let len = audio.len();
    let mono_raw: Vec<f32> = audio.l.iter().zip(&audio.r).map(|(a, b)| 0.5 * (a + b)).collect();
    let rms = atmosify_dsp::rms(&mono_raw).max(1e-6);
    let g = 0.1 / rms;
    let mono: Vec<f32> = mono_raw.iter().map(|v| v * g).collect();

    // ── Pass A ────────────────────────────────────────────────────────────────────
    let (n, hop) = (2048usize, 512usize);
    let n_frames = len / hop + 1;
    let win = hann(n);
    let bank = mel_bank(n, rate, 30.0, 16_000.0, N_BANDS);
    let bin_hz = rate as f32 / n as f32;
    let mut planner = RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(n);
    let dct: Vec<[f32; N_BANDS]> = (1..=N_MFCC)
        .map(|k| {
            let mut row = [0f32; N_BANDS];
            for (b, r) in row.iter_mut().enumerate() {
                *r = (PI * k as f32 * (b as f32 + 0.5) / N_BANDS as f32).cos();
            }
            row
        })
        .collect();
    let frames: Vec<FrameA> = (0..n_frames)
        .into_par_iter()
        .with_min_len(256)
        .map_init(
            || (vec![0f32; n], vec![Complex32::new(0.0, 0.0); n / 2 + 1], fft.make_scratch_vec()),
            |(buf, spec, scratch), t| {
                let c = t * hop;
                frame_into(&mono, c, &win, buf);
                fft.process_with_scratch(buf, spec, scratch).ok();
                let mut logband = [0f32; N_BANDS];
                let mut mfcc_in = [0f32; N_BANDS];
                for (b, (k0, w, _)) in bank.iter().enumerate() {
                    let e: f32 = w.iter().enumerate().map(|(i, wi)| wi * spec[k0 + i].norm_sqr()).sum();
                    logband[b] = (1.0 + 10.0 * e.sqrt()).ln();
                    mfcc_in[b] = (e + 1e-8).log10();
                }
                let mut mfcc = [0f32; N_MFCC];
                for (k, row) in dct.iter().enumerate() {
                    mfcc[k] = row.iter().zip(&mfcc_in).map(|(a, b)| a * b).sum::<f32>() / N_BANDS as f32;
                }
                // Centroid and flatness over 40 Hz – 16 kHz.
                let (k_lo, k_hi) = ((40.0 / bin_hz) as usize, ((16_000.0 / bin_hz) as usize).min(n / 2));
                let (mut num, mut den, mut logsum) = (0f64, 0f64, 0f64);
                for (k, s) in spec.iter().enumerate().take(k_hi + 1).skip(k_lo) {
                    let p = s.norm_sqr() as f64 + 1e-12;
                    num += k as f64 * bin_hz as f64 * p;
                    den += p;
                    logsum += p.ln();
                }
                let nb = (k_hi - k_lo + 1) as f64;
                let centroid = if den > 1e-9 { (num / den) as f32 } else { 0.0 };
                let flatness = ((logsum / nb).exp() / (den / nb)).min(1.0) as f32;
                // Level and stereo width straight from the (raw) samples under the window.
                let (a, b) = (c.saturating_sub(n / 2), (c + n / 2).min(len));
                let (mut em, mut es) = (0f64, 0f64);
                for i in a..b {
                    let (l, r) = (audio.l[i] as f64, audio.r[i] as f64);
                    let (m, s) = (0.5 * (l + r), 0.5 * (l - r));
                    em += m * m;
                    es += s * s;
                }
                let cnt = (b - a).max(1) as f64;
                let rms_db = (10.0 * (em / cnt).max(1e-12).log10()) as f32;
                let width = if em + es > 1e-14 { (es / (em + es)) as f32 } else { 0.0 };
                FrameA { logband, rms_db, centroid, flatness, mfcc, width }
            },
        )
        .collect();

    // SuperFlux: positive flux against the band-max-filtered frame μ hops back.
    let mu = 2usize;
    let low_bands = bank.iter().take_while(|(_, _, fc)| *fc < LOW_ONSET_HZ).count().max(2);
    let (onset, onset_low): (Vec<f32>, Vec<f32>) = (0..n_frames)
        .into_par_iter()
        .map(|t| {
            if t < mu {
                return (0.0, 0.0);
            }
            let (cur, prev) = (&frames[t].logband, &frames[t - mu].logband);
            let (mut all, mut low) = (0f32, 0f32);
            for b in 0..N_BANDS {
                let r = prev[b.saturating_sub(1)].max(prev[b]).max(prev[(b + 1).min(N_BANDS - 1)]);
                let d = (cur[b] - r).max(0.0);
                all += d;
                if b < low_bands {
                    low += d;
                }
            }
            (all, low)
        })
        .unzip();

    // ── Pass B: chroma ────────────────────────────────────────────────────────────
    let (nc, hc) = (8192usize, 2048usize);
    let n_chroma = len / hc + 1;
    let winc = hann(nc);
    let fftc = planner.plan_fft_forward(nc);
    let bin_c = rate as f32 / nc as f32;
    let (kc0, kc1) = ((65.0 / bin_c).ceil() as usize, ((4200.0 / bin_c) as usize).min(nc / 2));
    let pitch: Vec<(usize, usize, f32)> = (kc0..=kc1)
        .map(|k| {
            let p = 12.0 * (k as f32 * bin_c / 440.0).log2() + 69.0;
            let lo = p.floor();
            (lo.rem_euclid(12.0) as usize, (lo + 1.0).rem_euclid(12.0) as usize, p - lo)
        })
        .collect();
    let chroma: Vec<[f32; 12]> = (0..n_chroma)
        .into_par_iter()
        .with_min_len(64)
        .map_init(
            || (vec![0f32; nc], vec![Complex32::new(0.0, 0.0); nc / 2 + 1], fftc.make_scratch_vec()),
            |(buf, spec, scratch), t| {
                frame_into(&mono, t * hc, &winc, buf);
                fftc.process_with_scratch(buf, spec, scratch).ok();
                let mut c = [0f32; 12];
                for (i, &(a, b, frac)) in pitch.iter().enumerate() {
                    let m = (1.0 + 10.0 * spec[kc0 + i].norm()).ln();
                    c[a] += m * (1.0 - frac);
                    c[b] += m * frac;
                }
                let norm = c.iter().map(|v| v * v).sum::<f32>().sqrt();
                if norm > 1e-6 {
                    c.iter_mut().for_each(|v| *v /= norm);
                }
                c
            },
        )
        .collect();

    Features {
        rate,
        hop,
        onset,
        onset_low,
        rms_db: frames.iter().map(|f| f.rms_db).collect(),
        centroid: frames.iter().map(|f| f.centroid).collect(),
        flatness: frames.iter().map(|f| f.flatness).collect(),
        mfcc: frames.iter().map(|f| f.mfcc).collect(),
        width: frames.iter().map(|f| f.width).collect(),
        chroma_hop: hc,
        chroma,
        duration_s: audio.duration_s(),
    }
}
