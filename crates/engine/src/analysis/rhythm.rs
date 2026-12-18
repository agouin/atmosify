//! Rhythm (DESIGN §7.2, DSP baseline): tempo, beats and downbeats.
//!
//! - **Tempo**: autocorrelation of the (locally de-meaned) onset envelope, scored as a comb over
//!   1, 2 and 4 beat periods and weighted by a log-normal prior around 120 BPM (0.9 octave).
//! - **Beats**: Ellis (2007) dynamic programming, as in librosa: cumulative onset score with a
//!   log-squared tempo-deviation penalty (tightness 100), backtracked from the last strong beat,
//!   weak leading/trailing beats trimmed, each beat refined to the local onset peak.
//! - **Downbeats**: a Viterbi pass over the bar position of every beat (4/4), rewarding kicks
//!   (low-band onsets), harmonic changes (chroma) and energy rises on beat 1; switching bar phase
//!   costs a large fixed penalty (≈ 8 bars of evidence), so a phase holds through ambiguous
//!   four-on-the-floor passages and only moves for a real dropped or inserted beat.

use super::features::Features;

#[derive(Clone, Debug, Default)]
pub struct Rhythm {
    pub tempo_bpm: f32,
    /// 0..1: how clearly one tempo stands out.
    pub tempo_confidence: f32,
    pub beats: Vec<f64>,
    pub downbeats: Vec<f64>,
}

const BPM_MIN: f32 = 55.0;
const BPM_MAX: f32 = 215.0;
const TIGHTNESS: f32 = 100.0;
const BEATS_PER_BAR: usize = 4;

fn moving_average(x: &[f32], half: usize) -> Vec<f32> {
    let n = x.len();
    let mut pre = vec![0f64; n + 1];
    for i in 0..n {
        pre[i + 1] = pre[i] + x[i] as f64;
    }
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
            ((pre[b] - pre[a]) / (b - a) as f64) as f32
        })
        .collect()
}

/// The onset envelope with its slow trend removed (half-wave rectified).
pub fn detrended(onset: &[f32], fps: f64) -> Vec<f32> {
    let avg = moving_average(onset, (0.25 * fps) as usize);
    onset.iter().zip(&avg).map(|(o, a)| (o - a).max(0.0)).collect()
}

fn std(x: &[f32]) -> f32 {
    let n = x.len().max(2) as f64;
    let m = x.iter().map(|v| *v as f64).sum::<f64>() / n;
    (x.iter().map(|v| (*v as f64 - m).powi(2)).sum::<f64>() / (n - 1.0)).sqrt() as f32
}

fn zscore(x: &[f32]) -> Vec<f32> {
    let n = x.len().max(1) as f32;
    let m = x.iter().sum::<f32>() / n;
    let s = std(x).max(1e-6);
    x.iter().map(|v| (v - m) / s).collect()
}

/// Linear interpolation of `x` at fractional index `i`.
fn lerp_at(x: &[f32], i: f32) -> f32 {
    if i < 0.0 {
        return 0.0;
    }
    let a = i.floor() as usize;
    if a + 1 >= x.len() {
        return x.last().copied().unwrap_or(0.0);
    }
    let f = i - a as f32;
    x[a] * (1.0 - f) + x[a + 1] * f
}

/// Global tempo from the onset envelope: (BPM, confidence).
pub fn tempo(env: &[f32], fps: f64) -> (f32, f32) {
    let n = env.len();
    if n < (fps * 4.0) as usize {
        return (120.0, 0.0);
    }
    let m = env.iter().sum::<f32>() / n as f32;
    let x: Vec<f32> = env.iter().map(|v| v - m).collect();
    let max_lag = ((60.0 / BPM_MIN as f64 * 4.0 * fps) as usize + 2).min(n / 2);
    let ac: Vec<f32> = {
        use rayon::prelude::*;
        (0..=max_lag)
            .into_par_iter()
            .map(|lag| (0..n - lag).map(|t| x[t] as f64 * x[t + lag] as f64).sum::<f64>() / (n - lag) as f64)
            .map(|v| v as f32)
            .collect()
    };
    let a0 = ac[0].max(1e-12);
    let ac: Vec<f32> = ac.iter().map(|v| (v / a0).max(0.0)).collect();
    let score = |bpm: f32| -> f32 {
        let tau = (60.0 * fps) as f32 / bpm;
        let comb = lerp_at(&ac, tau) + 0.5 * lerp_at(&ac, 2.0 * tau) + 0.25 * lerp_at(&ac, 4.0 * tau);
        let oct = (bpm / 120.0).log2() / 0.9;
        comb * (-0.5 * oct * oct).exp()
    };
    let grid: Vec<f32> = (0..=((BPM_MAX - BPM_MIN) / 0.25) as usize).map(|i| BPM_MIN + i as f32 * 0.25).collect();
    let scores: Vec<f32> = grid.iter().map(|b| score(*b)).collect();
    let (bi, best) = scores.iter().copied().enumerate().fold((0, f32::MIN), |acc, (i, s)| if s > acc.1 { (i, s) } else { acc });
    // Refine by parabolic interpolation.
    let mut bpm = grid[bi];
    if bi > 0 && bi + 1 < grid.len() {
        let (a, b, c) = (scores[bi - 1], scores[bi], scores[bi + 1]);
        let d = a - 2.0 * b + c;
        if d.abs() > 1e-9 {
            bpm += (0.5 * (a - c) / d).clamp(-0.5, 0.5) * 0.25;
        }
    }
    let mean = scores.iter().sum::<f32>() / scores.len() as f32;
    let conf = if best > 0.0 { ((best - mean) / best).clamp(0.0, 1.0) } else { 0.0 };
    (bpm, conf)
}

/// Ellis DP beat tracker. Returns beat times (seconds).
pub fn track_beats(env: &[f32], fps: f64, bpm: f32) -> Vec<f64> {
    let n = env.len();
    if n < 8 || bpm <= 0.0 {
        return vec![];
    }
    let period = (60.0 * fps) as f32 / bpm;
    let s = std(env).max(1e-9);
    let norm: Vec<f32> = env.iter().map(|v| v / s).collect();
    // Local score: onset smoothed by a Gaussian of std period/32.
    let half = period.round() as isize;
    let kernel: Vec<f32> = (-half..=half).map(|k| (-0.5 * (k as f32 * 32.0 / period).powi(2)).exp()).collect();
    let local: Vec<f32> = (0..n as isize)
        .map(|i| {
            kernel
                .iter()
                .enumerate()
                .map(|(j, w)| {
                    let t = i + j as isize - half;
                    if t >= 0 && (t as usize) < n { w * norm[t as usize] } else { 0.0 }
                })
                .sum()
        })
        .collect();
    let max_local = local.iter().copied().fold(0f32, f32::max);
    let (lo_off, hi_off) = ((2.0 * period).round() as usize, (period / 2.0).round().max(1.0) as usize);
    let mut cum = vec![0f32; n];
    let mut back = vec![-1isize; n];
    let mut first = true;
    for i in 0..n {
        let mut best = f32::MIN;
        let mut arg = -1isize;
        if i >= hi_off {
            let j0 = i.saturating_sub(lo_off);
            for j in j0..=i - hi_off {
                let d = ((i - j) as f32 / period).ln();
                let v = cum[j] - TIGHTNESS * d * d;
                if v > best {
                    best = v;
                    arg = j as isize;
                }
            }
        }
        if arg < 0 || (first && local[i] < 0.01 * max_local) {
            cum[i] = local[i];
            back[i] = -1;
        } else {
            cum[i] = local[i] + best;
            back[i] = arg;
        }
        if first && local[i] >= 0.01 * max_local {
            first = false;
        }
    }
    // Last beat: the last local maximum of the cumulative score above half the median maximum.
    let maxima: Vec<usize> = (1..n.saturating_sub(1)).filter(|&i| cum[i] > cum[i - 1] && cum[i] >= cum[i + 1]).collect();
    if maxima.is_empty() {
        return vec![];
    }
    let mut vals: Vec<f32> = maxima.iter().map(|&i| cum[i]).collect();
    vals.sort_by(f32::total_cmp);
    let med = vals[vals.len() / 2];
    let last = *maxima.iter().rev().find(|&&i| cum[i] >= 0.5 * med).unwrap_or(maxima.last().unwrap());
    let mut idx = vec![];
    let mut i = last as isize;
    while i >= 0 {
        idx.push(i as usize);
        i = back[i as usize];
    }
    idx.reverse();
    // Trim weak beats at the edges.
    if !idx.is_empty() {
        let rms = (idx.iter().map(|&i| local[i] * local[i]).sum::<f32>() / idx.len() as f32).sqrt();
        let thr = 0.5 * rms;
        let start = idx.iter().position(|&i| local[i] >= thr).unwrap_or(0);
        let end = idx.iter().rposition(|&i| local[i] >= thr).map_or(idx.len(), |e| e + 1);
        idx = idx[start..end].to_vec();
    }
    // Refine each beat to the onset peak within ±2 frames (parabolic).
    idx.iter()
        .map(|&i| {
            let (a, b) = (i.saturating_sub(2), (i + 2).min(n - 1));
            let k = (a..=b).max_by(|x, y| local[*x].total_cmp(&local[*y])).unwrap_or(i);
            let mut f = k as f64;
            if k > 0 && k + 1 < n {
                let (l, c, r) = (local[k - 1], local[k], local[k + 1]);
                let d = l - 2.0 * c + r;
                if d.abs() > 1e-9 {
                    f += (0.5 * (l - r) / d).clamp(-0.5, 0.5) as f64;
                }
            }
            f / fps
        })
        .collect()
}

fn mean_chroma(f: &Features, a: f64, b: f64) -> [f32; 12] {
    let (i0, i1) = (f.chroma_at(a), f.chroma_at(b).max(f.chroma_at(a) + 1).min(f.chroma.len()));
    let mut c = [0f32; 12];
    for fr in &f.chroma[i0.min(f.chroma.len())..i1] {
        for k in 0..12 {
            c[k] += fr[k];
        }
    }
    let n = c.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n > 1e-9 {
        c.iter_mut().for_each(|v| *v /= n);
    }
    c
}

fn mean_db(f: &Features, a: f64, b: f64) -> f32 {
    let (i0, i1) = (f.frame_at(a), f.frame_at(b).max(f.frame_at(a) + 1).min(f.frames()));
    let s: f64 = f.rms_db[i0..i1].iter().map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>() / (i1 - i0).max(1) as f64;
    (10.0 * s.max(1e-12).log10()) as f32
}

/// Downbeats among `beats` (4/4), with optional extra evidence (crash times).
pub fn downbeats(f: &Features, beats: &[f64], crashes: &[f64]) -> Vec<f64> {
    let nb = beats.len();
    if nb < BEATS_PER_BAR * 2 {
        return beats.first().copied().into_iter().collect();
    }
    let peak = |x: &[f32], t: f64| -> f32 {
        let c = f.frame_at(t);
        let (a, b) = (c.saturating_sub(3), (c + 4).min(f.frames()));
        x[a..b].iter().copied().fold(0f32, f32::max)
    };
    let low: Vec<f32> = beats.iter().map(|&t| peak(&f.onset_low, t)).collect();
    let all: Vec<f32> = beats.iter().map(|&t| peak(&f.onset, t)).collect();
    let high: Vec<f32> = all.iter().zip(&low).map(|(a, l)| (a - l).max(0.0)).collect();
    let span = |i: usize, k: isize| -> f64 {
        let j = (i as isize + k).clamp(0, nb as isize - 1) as usize;
        beats[j]
    };
    let chroma_change: Vec<f32> = (0..nb)
        .map(|i| {
            let (a, b) = (mean_chroma(f, span(i, -2), beats[i]), mean_chroma(f, beats[i], span(i, 2)));
            1.0 - a.iter().zip(&b).map(|(x, y)| x * y).sum::<f32>()
        })
        .collect();
    let rise: Vec<f32> = (0..nb).map(|i| (mean_db(f, beats[i], span(i, 2)) - mean_db(f, span(i, -2), beats[i])).max(0.0)).collect();
    let (zl, zh, zc, zr) = (zscore(&low), zscore(&high), zscore(&chroma_change), zscore(&rise));
    let d: Vec<f32> = (0..nb)
        .map(|i| {
            let crash = if crashes.iter().any(|c| (c - beats[i]).abs() < 0.07) { 1.0 } else { 0.0 };
            zl[i] - 0.5 * zh[i] + 1.5 * zc[i] + 0.5 * zr[i] + crash
        })
        .collect();
    // Viterbi over the bar position of each beat.
    let m = BEATS_PER_BAR;
    let switch = 30.0f32;
    let mut score = vec![[0f32; BEATS_PER_BAR]; nb];
    let mut from = vec![[0usize; BEATS_PER_BAR]; nb];
    for s in 0..m {
        score[0][s] = if s == 0 { d[0] } else { 0.0 };
    }
    for i in 1..nb {
        let best_prev = (0..m).max_by(|a, b| score[i - 1][*a].total_cmp(&score[i - 1][*b])).unwrap();
        for s in 0..m {
            let cont = (s + m - 1) % m;
            let (mut v, mut arg) = (score[i - 1][cont], cont);
            if score[i - 1][best_prev] - switch > v {
                v = score[i - 1][best_prev] - switch;
                arg = best_prev;
            }
            score[i][s] = v + if s == 0 { d[i] } else { 0.0 };
            from[i][s] = arg;
        }
    }
    let mut s = (0..m).max_by(|a, b| score[nb - 1][*a].total_cmp(&score[nb - 1][*b])).unwrap();
    let mut states = vec![0usize; nb];
    for i in (0..nb).rev() {
        states[i] = s;
        s = from[i][s];
    }
    beats.iter().zip(&states).filter(|(_, s)| **s == 0).map(|(t, _)| *t).collect()
}

pub fn analyze(f: &Features, crashes: &[f64]) -> Rhythm {
    let fps = f.fps();
    let env = detrended(&f.onset, fps);
    let (bpm, conf) = tempo(&env, fps);
    let beats = track_beats(&env, fps, bpm);
    // The tempo the tracked beats actually keep (median inter-beat interval).
    let tempo_bpm = if beats.len() >= 8 {
        let mut ibi: Vec<f64> = beats.windows(2).map(|w| w[1] - w[0]).collect();
        ibi.sort_by(f64::total_cmp);
        (60.0 / ibi[ibi.len() / 2]) as f32
    } else {
        bpm
    };
    let downbeats = downbeats(f, &beats, crashes);
    Rhythm { tempo_bpm, tempo_confidence: conf, beats, downbeats }
}
