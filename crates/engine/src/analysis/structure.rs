//! Structure (DESIGN §7.3, DSP baseline): bars → self-similarity → boundaries → repetition
//! clusters → functional labels.
//!
//! 1. **Bar features**: chroma, MFCC (z-scored), energy, onset density, brightness, width and,
//!    with stems, each stem's active fraction.
//! 2. **Self-similarity** between bars: a product of RBF kernels over those feature groups,
//!    each scaled by its median pairwise distance.
//! 3. **Boundaries**: Foote checkerboard novelty at 4- and 8-bar scales, plus energy and stem
//!    changes; peaks on 4/8/16-bar phrase lines get a bonus (phrase origin chosen from the
//!    novelty itself), then greedy peak picking (≥ 4 bars and ≥ 6 s apart).
//! 4. **Clusters**: segments compared by their best-aligned diagonal of the self-similarity and
//!    by their mean features; average-linkage agglomeration. Letters by first appearance.
//! 5. **Labels** (§7.3 table): chorus = the most repeated loud cluster (with vocals, when stems
//!    tell); drop = the same without vocals or entered by a big energy jump; verse = the other
//!    repeated vocal cluster; pre-chorus / build = a short part right before a chorus / drop;
//!    intro / outro at the ends when quieter; breakdown = a big energy dip; solo = no vocals;
//!    bridge = a one-off after the second chorus. Same-label neighbours of one cluster merge.

use atmosify_core::analysis::{Section, SectionLabel};

use super::features::{Features, N_MFCC};
use crate::stems::Activity;

/// Per-stem activity for the structure analysis (names and envelopes, from the stems).
pub type StemCues<'a> = &'a [(String, Activity)];

#[derive(Clone, Debug)]
pub struct Bar {
    pub start: f64,
    pub end: f64,
    pub chroma: [f32; 12],
    pub mfcc: [f32; N_MFCC],
    /// Power-mean level (dBFS).
    pub db: f32,
    pub onset: f32,
    /// log2 of the spectral centroid (Hz).
    pub bright: f32,
    pub width: f32,
    /// Per stem: share of the bar it is active.
    pub stems: Vec<f32>,
}

/// Bar spans from downbeats; before the first and after the last downbeat the grid continues at
/// `bar_s`. Without downbeats: a plain `bar_s` grid.
pub fn bar_spans(downbeats: &[f64], duration: f64, bar_s: f64) -> Vec<(f64, f64)> {
    let bar_s = bar_s.max(0.5);
    let mut edges: Vec<f64> = vec![];
    match (downbeats.first(), downbeats.last()) {
        (Some(&first), Some(&last)) => {
            let mut t = first;
            let mut pre = vec![];
            while t - bar_s > 0.25 * bar_s {
                t -= bar_s;
                pre.push(t);
            }
            pre.reverse();
            edges.push(0.0);
            edges.extend(pre);
            edges.extend(downbeats.iter().copied().filter(|d| *d > 1e-3));
            let mut t = last + bar_s;
            while t < duration - 0.25 * bar_s {
                edges.push(t);
                t += bar_s;
            }
        }
        _ => {
            let mut t = 0.0;
            while t < duration - 0.25 * bar_s {
                edges.push(t);
                t += bar_s;
            }
        }
    }
    edges.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    let mut spans: Vec<(f64, f64)> = edges.windows(2).map(|w| (w[0], w[1])).collect();
    if let Some(&l) = edges.last()
        && duration - l > 1e-3
    {
        spans.push((l, duration));
    }
    spans
}

fn power_mean_db(x: &[f32]) -> f32 {
    if x.is_empty() {
        return -120.0;
    }
    let s: f64 = x.iter().map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>() / x.len() as f64;
    (10.0 * s.max(1e-12).log10()) as f32
}

pub fn bar_features(f: &Features, spans: &[(f64, f64)], stems: Option<StemCues>) -> Vec<Bar> {
    let mut bars: Vec<Bar> = spans
        .iter()
        .map(|&(a, b)| {
            let (i0, i1) = (f.frame_at(a), f.frame_at(b).max(f.frame_at(a) + 1).min(f.frames()));
            let n = (i1 - i0).max(1) as f32;
            let mut mfcc = [0f32; N_MFCC];
            for m in &f.mfcc[i0..i1] {
                for k in 0..N_MFCC {
                    mfcc[k] += m[k] / n;
                }
            }
            let (c0, c1) = (f.chroma_at(a), f.chroma_at(b).max(f.chroma_at(a) + 1).min(f.chroma.len()));
            let mut chroma = [0f32; 12];
            for c in &f.chroma[c0..c1] {
                for k in 0..12 {
                    chroma[k] += c[k];
                }
            }
            let cn = chroma.iter().map(|v| v * v).sum::<f32>().sqrt();
            if cn > 1e-9 {
                chroma.iter_mut().for_each(|v| *v /= cn);
            }
            let stems_frac = stems
                .map(|s| {
                    s.iter()
                        .map(|(_, act)| {
                            let (h0, h1) = ((a / act.hop_s as f64) as usize, ((b / act.hop_s as f64) as usize).min(act.db.len()));
                            if h1 <= h0 {
                                return 0.0;
                            }
                            act.db[h0..h1].iter().filter(|v| **v > act.threshold_db).count() as f32 / (h1 - h0) as f32
                        })
                        .collect()
                })
                .unwrap_or_default();
            Bar {
                start: a,
                end: b,
                chroma,
                mfcc,
                db: power_mean_db(&f.rms_db[i0..i1]),
                onset: f.onset[i0..i1].iter().sum::<f32>() / n,
                bright: f.centroid[i0..i1].iter().map(|c| c.max(50.0).log2()).sum::<f32>() / n,
                width: f.width[i0..i1].iter().sum::<f32>() / n,
                stems: stems_frac,
            }
        })
        .collect();
    // z-score MFCCs across bars.
    let nb = bars.len().max(1) as f32;
    for k in 0..N_MFCC {
        let m = bars.iter().map(|b| b.mfcc[k]).sum::<f32>() / nb;
        let s = (bars.iter().map(|b| (b.mfcc[k] - m).powi(2)).sum::<f32>() / nb).sqrt().max(1e-6);
        for b in &mut bars {
            b.mfcc[k] = (b.mfcc[k] - m) / s;
        }
    }
    bars
}

fn dist(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f32>().sqrt()
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// Feature groups of a bar (or a segment mean) for the similarity kernel.
fn groups(b: &Bar) -> [Vec<f32>; 4] {
    [b.chroma.to_vec(), b.mfcc.to_vec(), vec![b.db / 6.0, b.bright, b.onset.max(1e-6).ln()], b.stems.clone()]
}

const GROUP_W: [f32; 4] = [1.0, 1.2, 0.6, 1.0];

pub struct Kernel {
    sigma2: [f32; 4],
}

impl Kernel {
    fn fit(bars: &[Bar]) -> Kernel {
        let g: Vec<[Vec<f32>; 4]> = bars.iter().map(groups).collect();
        let mut sigma2 = [1f32; 4];
        let n = g.len();
        let step = (n / 120).max(1);
        for (k, s) in sigma2.iter_mut().enumerate() {
            let mut d = vec![];
            for i in (0..n).step_by(step) {
                for j in (i + 1..n).step_by(step) {
                    d.push(dist(&g[i][k], &g[j][k]));
                }
            }
            *s = median(d).max(1e-3).powi(2);
        }
        Kernel { sigma2 }
    }

    fn sim(&self, a: &[Vec<f32>; 4], b: &[Vec<f32>; 4]) -> f32 {
        let mut e = 0f32;
        let mut wsum = 0f32;
        for k in 0..4 {
            if a[k].is_empty() {
                continue;
            }
            e += GROUP_W[k] * dist(&a[k], &b[k]).powi(2) / self.sigma2[k];
            wsum += GROUP_W[k];
        }
        (-e / wsum.max(1e-6)).exp()
    }
}

pub fn ssm(bars: &[Bar]) -> (Vec<Vec<f32>>, Kernel) {
    let k = Kernel::fit(bars);
    let g: Vec<[Vec<f32>; 4]> = bars.iter().map(groups).collect();
    let n = bars.len();
    let mut s = vec![vec![0f32; n]; n];
    for i in 0..n {
        s[i][i] = 1.0;
        for j in i + 1..n {
            let v = k.sim(&g[i], &g[j]);
            s[i][j] = v;
            s[j][i] = v;
        }
    }
    (s, k)
}

/// Foote novelty at the start of every bar, half-width `l` bars, Gaussian-tapered.
pub fn novelty(s: &[Vec<f32>], l: usize) -> Vec<f32> {
    let n = s.len();
    let g = |u: f32| (-0.5 * (u / (0.5 * l as f32)).powi(2)).exp();
    (0..n)
        .map(|i| {
            if i == 0 {
                return 0.0;
            }
            let (mut acc, mut norm) = (0f32, 0f32);
            for a in i.saturating_sub(l)..(i + l).min(n) {
                for b in i.saturating_sub(l)..(i + l).min(n) {
                    let (pa, pb) = (a < i, b < i);
                    let sign = if pa == pb { 1.0 } else { -1.0 };
                    let w = g(a as f32 - i as f32 + 0.5) * g(b as f32 - i as f32 + 0.5);
                    acc += sign * w * s[a][b];
                    norm += w;
                }
            }
            (acc / norm.max(1e-6)).max(0.0)
        })
        .collect()
}

fn normalize_max(v: &mut [f32]) {
    let m = v.iter().copied().fold(0f32, f32::max);
    if m > 1e-9 {
        v.iter_mut().for_each(|x| *x /= m);
    }
}

/// Boundary bars (excluding 0) with confidences.
pub fn boundaries(bars: &[Bar], s: &[Vec<f32>]) -> Vec<(usize, f32)> {
    let n = bars.len();
    if n < 6 {
        return vec![];
    }
    let mut c = novelty(s, 4);
    normalize_max(&mut c);
    if n >= 20 {
        let mut c8 = novelty(s, 8);
        normalize_max(&mut c8);
        c.iter_mut().zip(&c8).for_each(|(a, b)| *a = 0.5 * *a + 0.5 * b);
    }
    // Energy and stem changes across ±2 bars.
    let mean = |a: usize, b: usize, f: &dyn Fn(&Bar) -> f32| -> f32 {
        let (a, b) = (a.min(n), b.min(n));
        if b <= a { 0.0 } else { bars[a..b].iter().map(f).sum::<f32>() / (b - a) as f32 }
    };
    let n_stems = bars[0].stems.len();
    for i in 1..n {
        let (p, q) = (i.saturating_sub(2), (i + 2).min(n));
        let e = (mean(i, q, &|b| b.db) - mean(p, i, &|b| b.db)).abs() / 9.0;
        let st = if n_stems > 0 {
            (0..n_stems).map(|k| (mean(i, q, &|b| b.stems[k]) - mean(p, i, &|b| b.stems[k])).abs()).sum::<f32>() / n_stems as f32
        } else {
            0.0
        };
        c[i] += 0.4 * e.min(1.0) + 0.6 * st;
    }
    // Phrase lines: the 4-bar grid offset that collects the most novelty.
    let origin = (0..4).max_by(|a, b| {
        let f = |o: usize| (0..n).filter(|i| i % 4 == o).map(|i| c[i]).sum::<f32>();
        f(*a).total_cmp(&f(*b))
    });
    let o = origin.unwrap_or(0);
    for (i, v) in c.iter_mut().enumerate() {
        let r = (i + 16 - o) % 16;
        let bonus = 1.0 + if r % 4 == 0 { 0.35 } else { 0.0 } + if r % 8 == 0 { 0.15 } else { 0.0 } + if r % 16 == 0 { 0.1 } else { 0.0 };
        *v *= bonus;
    }
    let peaks: Vec<usize> = (1..n).filter(|&i| c[i] >= c[i - 1] && (i + 1 >= n || c[i] >= c[i + 1]) && c[i] > 0.0).collect();
    let m = c.iter().skip(1).sum::<f32>() / (n - 1) as f32;
    let sd = (c.iter().skip(1).map(|v| (v - m).powi(2)).sum::<f32>() / (n - 1) as f32).sqrt();
    let thr = m + 0.4 * sd;
    let dur = bars.last().map_or(0.0, |b| b.end);
    let max_b = ((dur / 12.0) as usize).clamp(1, 24);
    let mut order = peaks.clone();
    order.sort_by(|a, b| c[*b].total_cmp(&c[*a]));
    let top = c.iter().copied().fold(0f32, f32::max).max(1e-6);
    let mut chosen: Vec<usize> = vec![];
    for i in order {
        if c[i] < thr || chosen.len() >= max_b {
            break;
        }
        let ok_edges = i >= 2 && n - i >= 2 && bars[i].start >= 4.0 && dur - bars[i].start >= 4.0;
        let far = chosen.iter().all(|&j| {
            let (a, b) = (i.min(j), i.max(j));
            b - a >= 4 && bars[b].start - bars[a].start >= 6.0
        });
        if ok_edges && far {
            chosen.push(i);
        }
    }
    chosen.sort();
    chosen.into_iter().map(|i| (i, (c[i] / top).clamp(0.2, 1.0))).collect()
}

#[derive(Clone, Debug)]
pub struct Seg {
    pub b0: usize,
    pub b1: usize,
    pub start: f64,
    pub end: f64,
    pub conf: f32,
    pub db: f32,
    /// Level change from the first to the second half (dB).
    pub rise: f32,
    /// Level jump into the segment: its first bar vs the bar before (dB).
    pub jump: f32,
    /// Onset density of the second half over the first (drums coming in: a build).
    pub density_rise: f32,
    pub stems: Vec<f32>,
    pub cluster: usize,
}

impl Seg {
    pub fn bars(&self) -> usize {
        self.b1 - self.b0
    }
}

fn mean_bar(bars: &[Bar]) -> Bar {
    let n = bars.len().max(1) as f32;
    let mut out = bars[0].clone();
    out.chroma = [0.0; 12];
    out.mfcc = [0.0; N_MFCC];
    out.stems = vec![0.0; bars[0].stems.len()];
    let (mut db, mut on, mut br, mut w) = (0f64, 0f32, 0f32, 0f32);
    for b in bars {
        for k in 0..12 {
            out.chroma[k] += b.chroma[k] / n;
        }
        for k in 0..N_MFCC {
            out.mfcc[k] += b.mfcc[k] / n;
        }
        for (k, s) in b.stems.iter().enumerate() {
            out.stems[k] += s / n;
        }
        db += 10f64.powf(b.db as f64 / 10.0);
        on += b.onset / n;
        br += b.bright / n;
        w += b.width / n;
    }
    out.db = (10.0 * (db / n as f64).max(1e-12).log10()) as f32;
    out.onset = on;
    out.bright = br;
    out.width = w;
    out
}

pub fn segments(bars: &[Bar], bounds: &[(usize, f32)]) -> Vec<Seg> {
    let mut edges = vec![(0usize, 1.0f32)];
    edges.extend_from_slice(bounds);
    let n = bars.len();
    (0..edges.len())
        .map(|k| {
            let (b0, conf) = edges[k];
            let b1 = edges.get(k + 1).map_or(n, |e| e.0);
            let mb = mean_bar(&bars[b0..b1]);
            let half = b0 + (b1 - b0) / 2;
            let (fa, fb) = (mean_bar(&bars[b0..half.max(b0 + 1)]), mean_bar(&bars[half.min(b1 - 1)..b1]));
            let jump = if b0 > 0 { bars[b0].db - bars[b0 - 1].db } else { 0.0 };
            let density_rise = fb.onset / fa.onset.max(1e-6);
            Seg { b0, b1, start: bars[b0].start, end: bars[b1 - 1].end, conf, db: mb.db, rise: fb.db - fa.db, jump, density_rise, stems: mb.stems, cluster: k }
        })
        .collect()
}

/// Similarity of two segments: the best-aligned diagonal of the SSM (±2 bars) and their means.
pub fn seg_sim(a: &Seg, b: &Seg, s: &[Vec<f32>], bars: &[Bar], k: &Kernel) -> f32 {
    let (la, lb) = (a.bars(), b.bars());
    let mut best = 0f32;
    for off in -2isize..=2 {
        let mut acc = 0f32;
        let mut cnt = 0;
        for i in 0..la {
            let j = i as isize + off;
            if j < 0 || j as usize >= lb {
                continue;
            }
            acc += s[a.b0 + i][b.b0 + j as usize];
            cnt += 1;
        }
        if cnt >= la.min(lb).div_ceil(2).max(1) {
            best = best.max(acc / cnt as f32);
        }
    }
    let ma = groups(&mean_bar(&bars[a.b0..a.b1]));
    let mb = groups(&mean_bar(&bars[b.b0..b.b1]));
    let mean_sim = k.sim(&ma, &mb);
    let ratio = la.min(lb) as f32 / la.max(lb) as f32;
    (0.6 * best + 0.4 * mean_sim) * if ratio < 0.5 { 0.85 } else { 1.0 }
}

const CLUSTER_THRESHOLD: f32 = 0.65;

/// Average-linkage clustering of segments; renumbers `cluster` by first appearance.
pub fn cluster(segs: &mut [Seg], s: &[Vec<f32>], bars: &[Bar], k: &Kernel) {
    let n = segs.len();
    let sim: Vec<Vec<f32>> = (0..n).map(|i| (0..n).map(|j| if i == j { 1.0 } else { seg_sim(&segs[i], &segs[j], s, bars, k) }).collect()).collect();
    let mut clusters: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    loop {
        let mut best = (0, 0, f32::MIN);
        for a in 0..clusters.len() {
            for b in a + 1..clusters.len() {
                let mut acc = 0f32;
                for &i in &clusters[a] {
                    for &j in &clusters[b] {
                        acc += sim[i][j];
                    }
                }
                let v = acc / (clusters[a].len() * clusters[b].len()) as f32;
                if v > best.2 {
                    best = (a, b, v);
                }
            }
        }
        if best.2 < CLUSTER_THRESHOLD || clusters.len() < 2 {
            break;
        }
        let merged = clusters.remove(best.1);
        clusters[best.0].extend(merged);
    }
    for (ci, members) in clusters.iter().enumerate() {
        for &i in members {
            segs[i].cluster = ci;
        }
    }
    // Renumber by first appearance.
    let mut map: Vec<Option<usize>> = vec![None; n];
    let mut next = 0;
    for sgm in segs.iter_mut() {
        let id = *map[sgm.cluster].get_or_insert_with(|| {
            next += 1;
            next - 1
        });
        sgm.cluster = id;
    }
}

/// Functional labels (§7.3) for clustered segments; returns sections with confidences.
pub fn label(segs: &[Seg], bars: &[Bar], vocal_idx: Option<usize>) -> Vec<Section> {
    let n = segs.len();
    if n == 0 {
        return vec![];
    }
    let mut dbs: Vec<f32> = bars.iter().map(|b| b.db).collect();
    dbs.sort_by(f32::total_cmp);
    let db_hi = dbs[(dbs.len() * 9 / 10).min(dbs.len() - 1)];
    let vocals = |s: &Seg| vocal_idx.map(|k| s.stems[k]);
    let n_clusters = segs.iter().map(|s| s.cluster).max().unwrap_or(0) + 1;
    let members = |c: usize| segs.iter().filter(move |s| s.cluster == c);
    let count = |c: usize| members(c).count();
    let loud = |s: &Seg| s.db - db_hi; // ≤ ~0
    let mut labels: Vec<Option<(SectionLabel, f32)>> = vec![None; n];

    // Chorus / drop: the most repeated loud cluster (vocals help, with stems).
    let chorus_score = |c: usize| -> f32 {
        let m: Vec<&Seg> = members(c).collect();
        let k = m.len() as f32;
        let e = m.iter().map(|s| loud(s)).sum::<f32>() / k;
        let v = vocal_idx.map_or(0.0, |_| m.iter().map(|s| vocals(s).unwrap_or(0.0)).sum::<f32>() / k);
        let interior = m.iter().filter(|s| s.b0 > 0 && s.b1 < bars.len()).count() as f32 / k;
        e / 6.0 + 0.4 * v + 0.3 * (k.min(4.0) / 4.0) + 0.2 * interior
    };
    let repeated: Vec<usize> = (0..n_clusters).filter(|&c| count(c) >= 2).collect();
    let chorus_c = if repeated.is_empty() {
        // Nothing repeats: the loudest segment carries the song.
        segs.iter().max_by(|a, b| a.db.total_cmp(&b.db)).map(|s| s.cluster)
    } else {
        repeated.iter().copied().max_by(|a, b| chorus_score(*a).total_cmp(&chorus_score(*b)))
    };
    if let Some(cc) = chorus_c {
        let m: Vec<&Seg> = members(cc).collect();
        let v = vocal_idx.map(|_| m.iter().map(|s| vocals(s).unwrap_or(0.0)).sum::<f32>() / m.len() as f32);
        let jumps = m.iter().filter(|s| s.jump >= 8.0).count() * 2 >= m.len();
        let is_drop = v.is_some_and(|v| v < 0.3) || jumps;
        let conf = if count(cc) >= 2 { 0.8 } else { 0.45 };
        for (i, s) in segs.iter().enumerate() {
            if s.cluster == cc && loud(s) > -9.0 {
                labels[i] = Some((if is_drop { SectionLabel::Drop } else { SectionLabel::Chorus }, conf));
            }
        }
    }
    // Verse: the other repeated cluster with the most vocals (or the most bars, without stems).
    let verse_c = repeated.iter().copied().filter(|c| Some(*c) != chorus_c).max_by(|a, b| {
        let f = |c: usize| -> f32 {
            let m: Vec<&Seg> = members(c).collect();
            let bars_total = m.iter().map(|s| s.bars()).sum::<usize>() as f32;
            let v = vocal_idx.map_or(0.0, |_| m.iter().map(|s| vocals(s).unwrap_or(0.0)).sum::<f32>() / m.len() as f32);
            v + 0.02 * bars_total
        };
        f(*a).total_cmp(&f(*b))
    });
    if let Some(vc) = verse_c {
        let m: Vec<&Seg> = members(vc).collect();
        let v = vocal_idx.map(|_| m.iter().map(|s| vocals(s).unwrap_or(0.0)).sum::<f32>() / m.len() as f32);
        if v.is_none_or(|v| v >= 0.3) {
            for (i, s) in segs.iter().enumerate() {
                if s.cluster == vc && labels[i].is_none() {
                    labels[i] = Some((SectionLabel::Verse, 0.65));
                }
            }
        }
    }
    let is_peak = |l: &Option<(SectionLabel, f32)>| matches!(l, Some((SectionLabel::Chorus | SectionLabel::Drop, _)));
    // Pre-chorus / build: a short part right before a chorus / drop.
    for i in 0..n.saturating_sub(1) {
        if !is_peak(&labels[i + 1]) || is_peak(&labels[i]) {
            continue;
        }
        let s = &segs[i];
        let next_drop = matches!(labels[i + 1], Some((SectionLabel::Drop, _)));
        let building = s.rise >= 3.0 || s.density_rise >= 1.4;
        let short = s.bars() <= 9 || (s.bars() <= 16 && building);
        let is_verse = matches!(labels[i], Some((SectionLabel::Verse, _)));
        if short && (!is_verse || s.bars() <= 4) && i > 0 {
            let no_vox = vocals(s).is_some_and(|v| v < 0.3);
            let lbl = if next_drop || (no_vox && building) || s.density_rise >= 1.5 {
                SectionLabel::Build
            } else {
                SectionLabel::PreChorus
            };
            labels[i] = Some((lbl, 0.6));
        }
    }
    // Intro: the leading run before the first chorus/drop without vocals (with stems), or the
    // first segment when it is quieter or short; outro: the tail after the last peak when it
    // fades or drops.
    let first_peak = (0..n).find(|&i| is_peak(&labels[i])).unwrap_or(n);
    for i in 0..first_peak {
        let s = &segs[i];
        let instrumental = vocals(s).is_some_and(|v| v < 0.3);
        let intro = match vocal_idx {
            Some(_) => instrumental,
            None => i == 0 && (loud(s) < -3.0 || s.bars() <= 8 || labels[0].is_none()),
        };
        if !intro && !(i == 0 && s.bars() <= 4) {
            break;
        }
        if !matches!(labels[i], Some((SectionLabel::Build | SectionLabel::PreChorus, _))) || i == 0 {
            labels[i] = Some((SectionLabel::Intro, if i == 0 { 0.8 } else { 0.6 }));
        }
    }
    if labels[0].is_none() && segs[0].bars() <= 8 {
        labels[0] = Some((SectionLabel::Intro, 0.6));
    }
    if n > 1 {
        let last = &segs[n - 1];
        let decays = last.rise < -2.0 || loud(last) < -4.0;
        if labels[n - 1].is_none() || (decays && !matches!(labels[n - 1], Some((SectionLabel::Chorus | SectionLabel::Drop, _)) if loud(last) > -3.0)) {
            labels[n - 1] = Some((SectionLabel::Outro, if decays { 0.8 } else { 0.5 }));
        }
    }
    // The rest: before the first peak, verses and builds; after it, breakdowns, solos, bridges.
    let mut peaks_seen = 0;
    for i in 0..n {
        if is_peak(&labels[i]) {
            peaks_seen += 1;
            continue;
        }
        if labels[i].is_some() {
            continue;
        }
        let s = &segs[i];
        let next_peak = i + 1 < n && is_peak(&labels[i + 1]);
        let lbl = if (s.rise >= 4.0 || s.density_rise >= 1.5) && next_peak {
            (SectionLabel::Build, 0.6)
        } else if peaks_seen == 0 {
            if vocals(s).is_some_and(|v| v < 0.3) { (SectionLabel::Build, 0.35) } else { (SectionLabel::Verse, 0.4) }
        } else if loud(s) <= -8.0 {
            (SectionLabel::Breakdown, 0.6)
        } else if vocals(s).is_some_and(|v| v < 0.2) && loud(s) > -6.0 {
            (SectionLabel::Solo, 0.5)
        } else if peaks_seen >= 2 && count(s.cluster) == 1 {
            (SectionLabel::Bridge, 0.55)
        } else if vocals(s).is_some_and(|v| v >= 0.5) {
            (SectionLabel::Verse, 0.45)
        } else if loud(s) <= -5.0 {
            (SectionLabel::Breakdown, 0.4)
        } else {
            (SectionLabel::Bridge, 0.4)
        };
        labels[i] = Some(lbl);
    }
    // Sections, merging same-label neighbours (the longer part names the cluster).
    let letter = |c: usize| char::from(b'A' + (c % 26) as u8);
    let mut out: Vec<Section> = vec![];
    let mut longest: Vec<f64> = vec![];
    for (i, s) in segs.iter().enumerate() {
        let (lbl, lconf) = labels[i].clone().unwrap_or((SectionLabel::Verse, 0.3));
        if let Some(prev) = out.last_mut()
            && prev.label == lbl
        {
            prev.end_s = s.end;
            prev.confidence = prev.confidence.max(s.conf.min(lconf));
            if s.end - s.start > *longest.last().unwrap() {
                prev.cluster = Some(letter(s.cluster));
                *longest.last_mut().unwrap() = s.end - s.start;
            }
            continue;
        }
        longest.push(s.end - s.start);
        let mut sec = Section::new(s.start, s.end, lbl);
        sec.cluster = Some(letter(s.cluster));
        sec.confidence = s.conf.min(lconf);
        out.push(sec);
    }
    out
}
