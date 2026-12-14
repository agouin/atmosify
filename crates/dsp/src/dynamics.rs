//! Offline, linked dynamics on planar multichannel buffers (DESIGN §12.1):
//! a 4×-oversampled true-peak limiter that does nothing when not needed, plus gentle "glue"
//! compression and "punch" transient emphasis. All gains are linked across channels so the
//! image never shifts.

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::loudness::{Oversampler, true_peak_multi};

fn apply_gain(chans: &mut [Vec<f32>], g: &[f32]) {
    chans.par_iter_mut().for_each(|c| c.iter_mut().zip(g).for_each(|(v, &g)| *v *= g));
}

/// Sliding minimum of `x` over the forward window `[t, t + w)`.
fn forward_min(x: &[f32], w: usize) -> Vec<f32> {
    let n = x.len();
    let mut out = vec![1f32; n];
    let mut dq: VecDeque<usize> = VecDeque::new();
    // Iterate backwards: window for t is [t, t+w).
    for t in (0..n).rev() {
        while dq.back().is_some_and(|&j| x[j] >= x[t]) {
            dq.pop_back();
        }
        dq.push_back(t);
        while dq.front().is_some_and(|&j| j >= t + w) {
            dq.pop_front();
        }
        out[t] = x[*dq.front().unwrap()];
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct LimiterReport {
    /// Maximum gain reduction applied (dB, ≥ 0).
    pub max_gr_db: f32,
    /// True peak after limiting (dBTP).
    pub true_peak_db: f32,
}

/// Linked true-peak limiter: 1.5 ms look-ahead, `release_ms` release. Iterates until the
/// measured true peak is at or below `ceiling_db` (+0.05 dB).
pub fn true_peak_limit(chans: &mut [Vec<f32>], rate: u32, ceiling_db: f32, release_ms: f32) -> LimiterReport {
    let len = chans.first().map_or(0, |c| c.len());
    let mut ceiling = 10f32.powf(ceiling_db / 20.0);
    let target = ceiling;
    let mut max_gr = 0f32;
    let os = Oversampler::new();
    for _ in 0..4 {
        let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
        let tp = true_peak_multi(&refs);
        if tp <= target * 1.0058 {
            return LimiterReport { max_gr_db: max_gr, true_peak_db: 20.0 * tp.max(1e-12).log10() };
        }
        // Required gain per sample (linked: max over channels).
        let thr = ceiling * 0.5;
        let env: Vec<f32> = (0..len)
            .into_par_iter()
            .map(|t| {
                let mut m = 0f32;
                for c in chans.iter() {
                    let a = c[t].abs().max(c.get(t + 1).map_or(0.0, |v| v.abs()));
                    if a > thr {
                        m = m.max(os.local_peak(c, t));
                    }
                }
                if m > ceiling { ceiling / m } else { 1.0 }
            })
            .collect();
        let la = ((rate as f32 * 1.5e-3) as usize).max(1);
        let g1 = forward_min(&env, la);
        // Moving average over (t − la, t]: guarantees g ≤ required at every peak.
        let mut g2 = vec![1f32; len];
        let mut acc = 0f64;
        for t in 0..len {
            acc += g1[t] as f64;
            if t >= la {
                acc -= g1[t - la] as f64;
            }
            g2[t] = (acc / la.min(t + 1) as f64) as f32;
            if t < la {
                // Window not full yet: be conservative.
                g2[t] = g2[t].min(g1[t]);
            }
        }
        let rc = 1.0 - (-1.0 / (release_ms * 1e-3 * rate as f32)).exp();
        let mut g = 1f32;
        for v in &mut g2 {
            // Attack follows the (already smooth) look-ahead curve; release rises toward 1.
            g = if *v < g { *v } else { (g + (1.0 - g) * rc).min(*v) };
            *v = g;
        }
        let gr = g2.iter().fold(1f32, |m, &v| m.min(v));
        max_gr = max_gr.max(-20.0 * gr.max(1e-6).log10());
        apply_gain(chans, &g2);
        ceiling *= 0.995; // tighten slightly if the oversampler underestimated
    }
    let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
    let tp = true_peak_multi(&refs);
    LimiterReport { max_gr_db: max_gr, true_peak_db: 20.0 * tp.max(1e-12).log10() }
}

/// Linked envelope (dB) of the per-sample channel power sum, one-pole attack/release.
fn linked_env_db(chans: &[Vec<f32>], rate: u32, attack_ms: f32, release_ms: f32) -> Vec<f32> {
    let len = chans.first().map_or(0, |c| c.len());
    let a = (-1.0 / (attack_ms * 1e-3 * rate as f32)).exp();
    let r = (-1.0 / (release_ms * 1e-3 * rate as f32)).exp();
    let mut e = 0f32;
    let mut out = vec![0f32; len];
    for (t, o) in out.iter_mut().enumerate() {
        let p: f32 = chans.iter().map(|c| c[t] * c[t]).sum();
        let k = if p > e { a } else { r };
        e = k * e + (1.0 - k) * p;
        *o = 10.0 * (e + 1e-12).log10();
    }
    out
}

/// Gentle bus compression ("glue", 0..1): ratio up to 3:1, threshold relative to the loud
/// passages (95th-percentile envelope), soft knee. No make-up: loudness normalisation follows.
pub fn glue(chans: &mut [Vec<f32>], rate: u32, amount: f32) {
    if amount <= 0.0 || chans.is_empty() {
        return;
    }
    let env = linked_env_db(chans, rate, 10.0, 150.0);
    let mut sorted: Vec<f32> = env.iter().copied().step_by(64).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p95 = sorted[(sorted.len() as f32 * 0.95) as usize % sorted.len().max(1)];
    let thr = p95 - 4.0 - 8.0 * amount;
    let ratio = 1.0 + 2.0 * amount;
    let knee = 6.0;
    let g: Vec<f32> = env
        .par_iter()
        .map(|&x| {
            let over = x - thr;
            let red = if over <= -knee / 2.0 {
                0.0
            } else if over >= knee / 2.0 {
                over * (1.0 - 1.0 / ratio)
            } else {
                let o = over + knee / 2.0;
                (1.0 - 1.0 / ratio) * o * o / (2.0 * knee)
            };
            10f32.powf(-red / 20.0)
        })
        .collect();
    apply_gain(chans, &g);
}

/// Transient emphasis ("punch", 0..1): boosts where a fast envelope exceeds a slow one,
/// up to +6 dB at full amount. Linked across channels.
pub fn punch(chans: &mut [Vec<f32>], rate: u32, amount: f32) {
    if amount <= 0.0 || chans.is_empty() {
        return;
    }
    let fast = linked_env_db(chans, rate, 1.0, 40.0);
    let slow = linked_env_db(chans, rate, 30.0, 300.0);
    let g: Vec<f32> = fast
        .par_iter()
        .zip(slow.par_iter())
        .map(|(&f, &s)| {
            let boost = ((f - s).max(0.0) * 0.5 * amount).min(6.0 * amount);
            10f32.powf(boost / 20.0)
        })
        .collect();
    apply_gain(chans, &g);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_meets_ceiling_and_is_a_noop_when_not_needed() {
        let rate = 48_000;
        let mk = |a: f32| -> Vec<f32> { (0..rate).map(|i| a * (i as f32 * 0.05).sin() * if i % 4800 < 100 { 1.0 } else { 0.3 }).collect() };
        let mut quiet = vec![mk(0.5), mk(0.5)];
        let before = quiet.clone();
        let r = true_peak_limit(&mut quiet, rate as u32, -1.0, 80.0);
        assert_eq!(quiet, before);
        assert_eq!(r.max_gr_db, 0.0);

        let mut loud = vec![mk(1.4), mk(1.2)];
        let r = true_peak_limit(&mut loud, rate as u32, -1.0, 80.0);
        assert!(r.true_peak_db <= -0.95, "{r:?}");
        assert!(r.max_gr_db > 3.0);
    }
}

/// Split-band de-esser for one channel (DESIGN §2.2: horn tweeters reveal sibilance). The band
/// above ~5.5 kHz is turned down while it dominates the signal (its share of the power above
/// `THRESH`), by up to `depth` × 12 dB. LR4 split, so low + high recombine to an all-pass.
/// Stateful and sample-by-sample, so the renderer can warm it up like its IIR filters.
#[derive(Clone, Debug)]
pub struct DeEsser {
    lo: crate::Chain,
    hi: crate::Chain,
    env_hi: f32,
    env_all: f32,
    att: f32,
    rel: f32,
    depth: f32,
}

impl DeEsser {
    const THRESH: f32 = 0.3;
    const CROSSOVER_HZ: f32 = 5500.0;

    pub fn new(rate: u32, depth: f32) -> DeEsser {
        let fs = rate as f32;
        let coef = |ms: f32| (-1.0 / (ms * 1e-3 * fs)).exp();
        DeEsser {
            lo: crate::Chain::lr4_lowpass(fs, Self::CROSSOVER_HZ),
            hi: crate::Chain::lr4_highpass(fs, Self::CROSSOVER_HZ),
            env_hi: 0.0,
            env_all: 0.0,
            att: coef(1.0),
            rel: coef(60.0),
            depth: depth.clamp(0.0, 1.0),
        }
    }

    pub fn process_buf(&mut self, buf: &mut [f32]) {
        let floor = crate::biquad_floor();
        let max_cut = 10f32.powf(-12.0 * self.depth / 20.0);
        for v in buf.iter_mut() {
            let x = *v;
            let (l, h) = (self.lo.process(x), self.hi.process(x));
            let (ph, pa) = (h * h, x * x);
            let fol = |env: f32, p: f32, att: f32, rel: f32| if p > env { att * env + (1.0 - att) * p } else { rel * env + (1.0 - rel) * p };
            self.env_hi = fol(self.env_hi, ph, self.att, self.rel);
            self.env_all = fol(self.env_all, pa, self.att, self.rel);
            let share = self.env_hi / (self.env_all + floor);
            let g = if share > Self::THRESH { (Self::THRESH / share).sqrt().powf(self.depth * 2.0).max(max_cut) } else { 1.0 };
            *v = l + g * h;
        }
    }
}

#[cfg(test)]
mod deess_tests {
    use super::*;

    #[test]
    fn deesser_cuts_sibilance_and_leaves_tones() {
        let rate = 48_000u32;
        let n = rate as usize;
        let tone: Vec<f32> = (0..n).map(|i| 0.3 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / rate as f32).sin()).collect();
        let hiss: Vec<f32> = {
            let mut x = crate::pink_noise(n, 4);
            let mut hp = crate::Chain::lr4_highpass(rate as f32, 7000.0);
            hp.process_buf(&mut x);
            x.iter().map(|v| v * 6.0).collect()
        };
        let mut a = tone.clone();
        DeEsser::new(rate, 1.0).process_buf(&mut a);
        let mut b = hiss.clone();
        DeEsser::new(rate, 1.0).process_buf(&mut b);
        let db = |x: &[f32], y: &[f32]| 20.0 * (crate::rms(&x[n / 4..]) / crate::rms(&y[n / 4..])).log10();
        assert!(db(&a, &tone).abs() < 0.5, "tone changed {:.2} dB", db(&a, &tone));
        assert!(db(&b, &hiss) < -6.0, "hiss only {:.2} dB", db(&b, &hiss));
    }
}
