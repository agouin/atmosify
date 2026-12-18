//! Scene → speaker feeds (DESIGN §11), the scene-bus remaster and the per-render master (§12.1).
//!
//! Rendering is chunk-parallel over time: every object's processing is either FIR (delay,
//! velvet decorrelation: exact given history) or IIR filters warmed up over a pre-roll, so the
//! output is identical regardless of chunking and thread count (determinism, §15.4).

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use atmosify_core::geom::db_to_lin;
use atmosify_core::{Layout, ParamValues, Scene};
use atmosify_dsp::decorr::Velvet;
use atmosify_dsp::dynamics::{self, DeEsser, LimiterReport};
use atmosify_dsp::loudness::{self, channel_weight};
use atmosify_dsp::{Biquad, Chain};
use rayon::prelude::*;

use crate::decompose::LayerSet;
use crate::panner::Panner;
use crate::progress::Progress;

const CHUNK: usize = 1 << 16;
const WARM: usize = 8192;

struct PBlock {
    start: usize,
    end: usize,
    gains: Vec<f32>,
    interp: usize,
}

struct Prepared<'a> {
    src: &'a [f32],
    sign: f32,
    delay: usize,
    decor: Option<(Velvet, f32)>,
    chain: Chain,
    deess: Option<DeEsser>,
    blocks: Vec<PBlock>,
}

impl Prepared<'_> {
    /// Blocks overlapping `[c0, c1)` (blocks are sorted and contiguous).
    fn range(&self, c0: usize, c1: usize) -> std::ops::Range<usize> {
        let a = self.blocks.partition_point(|b| b.end <= c0);
        let z = self.blocks.partition_point(|b| b.start < c1);
        a..z.max(a)
    }

    /// Audible anywhere in `[c0, c1)`: a block there has gain, or glides in from one that had.
    fn active_in(&self, c0: usize, c1: usize) -> bool {
        self.range(c0, c1).any(|i| {
            let b = &self.blocks[i];
            b.gains.iter().any(|g| *g != 0.0) || (i > 0 && b.interp > 0 && self.blocks[i - 1].gains.iter().any(|g| *g != 0.0))
        })
    }
}

fn prepare<'a>(scene: &Scene, layers: &'a LayerSet, layout: &Layout) -> Result<Vec<Prepared<'a>>> {
    let panner = Panner::new(layout);
    let rate = scene.rate as f32;
    let len = layers.len;
    let mut out: Vec<Prepared> = Vec::with_capacity(scene.objects.len());
    let mut unit: Vec<Vec<Vec<f32>>> = Vec::with_capacity(scene.objects.len());
    for o in &scene.objects {
        let layer = layers.get(&o.source.layer).ok_or_else(|| anyhow!("scene references unknown layer `{}`", o.source.layer))?;
        let fx = &o.fx;
        let mut chain = Chain::default();
        if let Some(f) = fx.hpf_hz {
            chain.0.extend(Chain::lr4_highpass(rate, f).0);
        }
        if let Some(f) = fx.lpf_hz {
            chain.0.extend(Chain::lr4_lowpass(rate, f).0);
        }
        let mut blocks = Vec::with_capacity(o.blocks.len());
        let mut units = Vec::with_capacity(o.blocks.len());
        for b in &o.blocks {
            let g = if fx.lfe_only {
                let mut g = vec![0.0; layout.channels()];
                if let Some(i) = panner.lfe() {
                    g[i] = 1.0;
                }
                g
            } else {
                panner.gains_vec(b.pos, b.size)
            };
            units.push(g.clone());
            let lin = db_to_lin(b.gain_db);
            blocks.push(PBlock {
                start: b.start.min(len as u64) as usize,
                end: b.start.saturating_add(b.dur).min(len as u64) as usize,
                gains: g.iter().map(|x| x * lin).collect(),
                interp: b.interp as usize,
            });
        }
        unit.push(units);
        out.push(Prepared {
            src: layer.ch(o.source.channel),
            sign: if fx.invert { -1.0 } else { 1.0 },
            delay: (fx.delay_ms.max(0.0) * 1e-3 * rate).round() as usize,
            decor: (fx.decorrelate > 0.0).then(|| (Velvet::new(scene.rate, fx.decorr_seed, 25.0, 1000.0), fx.decorrelate.min(1.0))),
            chain,
            deess: (fx.deess > 0.0).then(|| DeEsser::new(scene.rate, fx.deess)),
            blocks,
        });
    }
    // Linked pairs: as the two channels of a stereo layer converge on the same speakers,
    // scale both by 1/√(1+ρ) so coherent content keeps its power (ρ = overlap of unit gains).
    let mut groups: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, o) in scene.objects.iter().enumerate() {
        if let Some(id) = o.link {
            groups.entry(id).or_default().push(i);
        }
    }
    // Blocks are matched by time (the partner's block playing at each block's start), so pairs
    // with different automation (Director, accents) still normalise correctly.
    let scales = |x: usize, y: usize, out: &[Prepared]| -> Vec<f32> {
        out[x]
            .blocks
            .iter()
            .enumerate()
            .map(|(k, b)| {
                let j = out[y].blocks.partition_point(|o| o.start <= b.start).saturating_sub(1);
                let rho: f32 = unit[x][k].iter().zip(&unit[y][j.min(unit[y].len().saturating_sub(1))]).map(|(p, q)| p * q).sum();
                1.0 / (1.0 + rho.max(0.0)).sqrt()
            })
            .collect()
    };
    for idx in groups.values().filter(|v| v.len() == 2) {
        let (a, b) = (idx[0], idx[1]);
        if unit[a].is_empty() || unit[b].is_empty() {
            continue;
        }
        let (sa, sb) = (scales(a, b, &out), scales(b, a, &out));
        for (blk, s) in out[a].blocks.iter_mut().zip(sa) {
            blk.gains.iter_mut().for_each(|g| *g *= s);
        }
        for (blk, s) in out[b].blocks.iter_mut().zip(sb) {
            blk.gains.iter_mut().for_each(|g| *g *= s);
        }
    }
    Ok(out)
}

fn render_chunk(objs: &[Prepared], c0: usize, c1: usize, n_ch: usize) -> Vec<Vec<f32>> {
    let n = c1 - c0;
    let mut out = vec![vec![0f32; n]; n_ch];
    let mut x: Vec<f32> = Vec::with_capacity(n + WARM);
    let mut v: Vec<f32> = Vec::with_capacity(n + WARM);
    for o in objs {
        // Skip objects with no active block in this chunk.
        if !o.active_in(c0, c1) {
            continue;
        }
        let iir = !o.chain.is_empty() || o.deess.is_some();
        let w0 = if iir { c0.saturating_sub(WARM) } else { c0 };
        x.clear();
        x.extend((w0..c1).map(|t| if t >= o.delay { o.src[t - o.delay] * o.sign } else { 0.0 }));
        if let Some((vel, amt)) = &o.decor {
            v.clear();
            v.resize(c1 - w0, 0.0);
            for &(d, g) in &vel.taps {
                for (i, vv) in v.iter_mut().enumerate() {
                    let t = w0 + i;
                    if t >= o.delay + d {
                        *vv += g * o.src[t - o.delay - d] * o.sign;
                    }
                }
            }
            let (a, b) = ((1.0 - amt).sqrt(), amt.sqrt());
            x.iter_mut().zip(&v).for_each(|(x, v)| *x = a * *x + b * v);
        }
        if !o.chain.is_empty() {
            let mut ch = o.chain.clone();
            ch.process_buf(&mut x);
        }
        if let Some(d) = &o.deess {
            d.clone().process_buf(&mut x);
        }
        let x = &x[c0 - w0..];
        for bi in o.range(c0, c1) {
            let b = &o.blocks[bi];
            let (s, e) = (b.start.max(c0), b.end.min(c1));
            if s >= e {
                continue;
            }
            let prev = if bi > 0 && b.interp > 0 { Some(&o.blocks[bi - 1].gains) } else { None };
            for (ch, &g) in b.gains.iter().enumerate() {
                let g0 = prev.map_or(g, |p| p[ch]);
                if g == 0.0 && g0 == 0.0 {
                    continue;
                }
                let dst = &mut out[ch];
                for t in s..e {
                    let gi = if t < b.start + b.interp && prev.is_some() {
                        let u = (t - b.start) as f32 / b.interp as f32;
                        g0 + (g - g0) * u
                    } else {
                        g
                    };
                    dst[t - c0] += gi * x[t - c0];
                }
            }
        }
    }
    out
}

/// Render `scene` to `layout` (planar, one Vec per speaker in canonical order).
pub fn render_scene(scene: &Scene, layers: &LayerSet, layout: &Layout, progress: Option<&Progress>) -> Result<Vec<Vec<f32>>> {
    let objs = prepare(scene, layers, layout)?;
    let len = layers.len;
    let n_ch = layout.channels();
    let mut out = vec![vec![0f32; len]; n_ch];
    let starts: Vec<usize> = (0..len).step_by(CHUNK).collect();
    let batch = (rayon::current_num_threads() * 2).max(2);
    for (bi, group) in starts.chunks(batch).enumerate() {
        if let Some(p) = progress {
            p.check()?;
            p.set((bi * batch) as f32 / starts.len().max(1) as f32);
        }
        let parts: Vec<(usize, Vec<Vec<f32>>)> =
            group.par_iter().map(|&c0| (c0, render_chunk(&objs, c0, (c0 + CHUNK).min(len), n_ch))).collect();
        for (c0, part) in parts {
            for (ch, buf) in part.into_iter().enumerate() {
                out[ch][c0..c0 + buf.len()].copy_from_slice(&buf);
            }
        }
    }
    Ok(out)
}

/// Room finishing per speaker: high-pass (heights) and trim.
pub fn finish_speakers(chans: &mut [Vec<f32>], layout: &Layout, rate: u32) {
    chans.par_iter_mut().zip(layout.speakers.par_iter()).for_each(|(c, s)| {
        if let Some(f) = s.hpf_hz {
            Chain::lr4_highpass(rate as f32, f).process_buf(c);
        }
        if s.trim_db != 0.0 {
            let g = db_to_lin(s.trim_db);
            c.iter_mut().for_each(|v| *v *= g);
        }
    });
}

/// Scene-bus remaster (§12.1 step 2): tone EQ on every non-LFE speaker, then linked punch/glue.
pub fn remaster(chans: &mut [Vec<f32>], layout: &Layout, p: &ParamValues, rate: u32) {
    let fs = rate as f32;
    let mut eq = Chain::default();
    let tilt = p.f("tilt_db");
    if tilt != 0.0 {
        eq.push(Biquad::low_shelf(fs, 1000.0, -tilt / 2.0));
        eq.push(Biquad::high_shelf(fs, 1000.0, tilt / 2.0));
    }
    if p.f("bass_db") != 0.0 {
        eq.push(Biquad::low_shelf(fs, 100.0, p.f("bass_db")));
    }
    if p.f("presence_db") != 0.0 {
        eq.push(Biquad::peaking(fs, 3000.0, 0.8, p.f("presence_db")));
    }
    if p.f("air_db") != 0.0 {
        eq.push(Biquad::high_shelf(fs, 10_000.0, p.f("air_db")));
    }
    if !eq.is_empty() {
        chans.par_iter_mut().zip(layout.speakers.par_iter()).filter(|(_, s)| !s.lfe).for_each(|(c, _)| eq.clone().process_buf(c));
    }
    dynamics::punch(chans, rate, p.f("punch"));
    dynamics::glue(chans, rate, p.f("glue"));
}

pub fn weights(layout: &Layout) -> Vec<f32> {
    layout.speakers.iter().map(|s| channel_weight(s.azimuth(), s.elevation(), s.lfe)).collect()
}

pub fn loudness(chans: &[Vec<f32>], layout: &Layout, rate: u32) -> f32 {
    let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
    loudness::measure(&refs, &weights(layout), rate).integrated
}

#[derive(Clone, Debug, Default)]
pub struct MasterReport {
    pub lufs_before: f32,
    pub gain_db: f32,
    pub lufs: f32,
    pub true_peak_db: f32,
    pub limiter_gr_db: f32,
}

/// Per-render master (§12.1 step 4): BS.1770 trim to `target` (None = keep level), then a linked
/// true-peak limiter at `ceiling_db` (a no-op when gain alone meets the target). With
/// `preserve_dynamics`, the trim backs off so the limiter never has to take more than 1 dB.
pub fn master(chans: &mut [Vec<f32>], layout: &Layout, rate: u32, target: Option<f32>, ceiling_db: f32, preserve_dynamics: bool) -> MasterReport {
    let before = loudness(chans, layout, rate);
    let mut gain_db = match target {
        Some(t) if before > -70.0 => t - before,
        _ => 0.0,
    };
    if preserve_dynamics && gain_db > 0.0 {
        let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
        let tp = 20.0 * loudness::true_peak_multi(&refs).max(1e-9).log10();
        let over = tp + gain_db - ceiling_db - 1.0;
        if over > 0.0 {
            gain_db = (gain_db - over).max(0.0);
        }
    }
    if gain_db != 0.0 {
        let g = db_to_lin(gain_db);
        chans.par_iter_mut().for_each(|c| c.iter_mut().for_each(|v| *v *= g));
    }
    let LimiterReport { max_gr_db, true_peak_db } = dynamics::true_peak_limit(chans, rate, ceiling_db, 80.0);
    MasterReport { lufs_before: before, gain_db, lufs: loudness(chans, layout, rate), true_peak_db, limiter_gr_db: max_gr_db }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our BS.1770 implementation agrees with libebur128's Rust port on a 5.1 render.
    #[test]
    fn loudness_matches_ebur128() {
        let rate = 48_000u32;
        let layout = Layout::builtin("5.1").unwrap();
        let n = rate as usize * 6;
        let chans: Vec<Vec<f32>> = (0..6)
            .map(|c| {
                let mut x = atmosify_dsp::pink_noise(n, c as u32 + 1);
                let g = [1.0, 0.8, 0.5, 0.0, 0.3, 0.3][c];
                x.iter_mut().for_each(|v| *v *= g);
                x
            })
            .collect();
        let ours = loudness(&chans, &layout, rate);
        let mut e = ebur128::EbuR128::new(6, rate, ebur128::Mode::I).unwrap();
        use ebur128::Channel::*;
        e.set_channel_map(&[Left, Right, Center, Unused, LeftSurround, RightSurround]).unwrap();
        let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
        e.add_frames_planar_f32(&refs).unwrap();
        let theirs = e.loudness_global().unwrap() as f32;
        assert!((ours - theirs).abs() < 0.05, "ours {ours} vs ebur128 {theirs}");
    }
}
