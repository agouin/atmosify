//! Allocentric (cube-balance) object panner, after the Cartesian path of ITU-R BS.2127
//! (DESIGN §11): speakers are grouped into layers by height, rows by depth, and ordered by x.
//! A position pans separably — between layers (z), rows (y) and neighbours (x) — with
//! power-preserving sine/cosine laws. A source exactly at a speaker drives only that speaker,
//! which is what makes Immersion 0 reproduce the original.
//!
//! Height fold-down: a height layer only covers depths within 1.0 of its own rows; beyond that
//! elevation fades back to ear level (on 5.1.2-RH, "up" in front stays at ear level).

use atmosify_core::{Layout, Vec3};

#[derive(Clone, Debug)]
struct Row {
    y: f32,
    spk: Vec<(f32, usize)>,
}

#[derive(Clone, Debug)]
struct PLayer {
    z: f32,
    rows: Vec<Row>,
    members: Vec<usize>,
    y_min: f32,
    y_max: f32,
}

#[derive(Clone, Debug)]
pub struct Panner {
    channels: usize,
    layers: Vec<PLayer>,
    lfe: Option<usize>,
}

/// Index pair and interpolation weight bracketing `v` in ascending `keys`.
fn bracket(keys: &[f32], v: f32) -> (usize, usize, f32) {
    let n = keys.len();
    if n == 1 || v <= keys[0] {
        return (0, 0, 0.0);
    }
    if v >= keys[n - 1] {
        return (n - 1, n - 1, 0.0);
    }
    let i = keys.windows(2).position(|w| v >= w[0] && v <= w[1]).unwrap_or(0);
    let t = (v - keys[i]) / (keys[i + 1] - keys[i]).max(1e-6);
    (i, i + 1, t)
}

fn pan2(t: f32) -> (f32, f32) {
    let a = t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    (a.cos(), a.sin())
}

impl Panner {
    pub fn new(layout: &Layout) -> Panner {
        let mut layers: Vec<PLayer> = vec![];
        for (i, s) in layout.speakers.iter().enumerate() {
            if s.lfe {
                continue;
            }
            let li = match layers.iter().position(|l| (l.z - s.pos.z).abs() < 0.2) {
                Some(li) => li,
                None => {
                    layers.push(PLayer { z: s.pos.z, rows: vec![], members: vec![], y_min: 0.0, y_max: 0.0 });
                    layers.len() - 1
                }
            };
            let layer = &mut layers[li];
            layer.members.push(i);
            match layer.rows.iter_mut().find(|r| (r.y - s.pos.y).abs() < 0.1) {
                Some(r) => r.spk.push((s.pos.x, i)),
                None => layer.rows.push(Row { y: s.pos.y, spk: vec![(s.pos.x, i)] }),
            }
        }
        for l in &mut layers {
            l.rows.sort_by(|a, b| a.y.total_cmp(&b.y));
            for r in &mut l.rows {
                r.spk.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            l.y_min = l.rows.first().map_or(0.0, |r| r.y);
            l.y_max = l.rows.last().map_or(0.0, |r| r.y);
        }
        layers.sort_by(|a, b| a.z.total_cmp(&b.z));
        Panner { channels: layout.channels(), layers, lfe: layout.lfe_index() }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn lfe(&self) -> Option<usize> {
        self.lfe
    }

    fn pan_layer(&self, l: &PLayer, pos: Vec3, w: f32, out: &mut [f32]) {
        let ys: Vec<f32> = l.rows.iter().map(|r| r.y).collect();
        let (r0, r1, ty) = bracket(&ys, pos.y);
        let rows: [(usize, f32); 2] = if r0 == r1 {
            [(r0, 1.0), (r1, 0.0)]
        } else {
            let (a, b) = pan2(ty);
            [(r0, a), (r1, b)]
        };
        for (ri, gr) in rows {
            if gr <= 0.0 {
                continue;
            }
            let row = &l.rows[ri];
            let xs: Vec<f32> = row.spk.iter().map(|s| s.0).collect();
            let (s0, s1, tx) = bracket(&xs, pos.x);
            if s0 == s1 {
                out[row.spk[s0].1] += w * gr;
            } else {
                let (a, b) = pan2(tx);
                out[row.spk[s0].1] += w * gr * a;
                out[row.spk[s1].1] += w * gr * b;
            }
        }
    }

    /// Gains for a point source at `pos` with spread `size` (0..1). Power-normalised.
    pub fn gains(&self, pos: Vec3, size: f32, out: &mut [f32]) {
        out.iter_mut().for_each(|g| *g = 0.0);
        if self.layers.is_empty() {
            return;
        }
        let pos = pos.clamped();
        let zs: Vec<f32> = self.layers.iter().map(|l| l.z).collect();
        let n = zs.len();
        // Always bracket between two layers when there are several, so a source at or above
        // the top layer can still fold down when that layer doesn't cover its depth.
        let (lo, hi, mut tz) = if n >= 2 && pos.z >= zs[n - 1] {
            (n - 2, n - 1, 1.0)
        } else {
            bracket(&zs, pos.z)
        };
        if hi != lo {
            let h = &self.layers[hi];
            let d = (h.y_min - pos.y).max(pos.y - h.y_max).max(0.0);
            tz *= 1.0 - (d - 1.0).clamp(0.0, 1.0);
        }
        let (wl, wh) = pan2(tz);
        self.pan_layer(&self.layers[lo], pos, if lo == hi { 1.0 } else { wl }, out);
        if hi != lo && wh > 0.0 {
            self.pan_layer(&self.layers[hi], pos, wh, out);
        }
        if size > 0.0 {
            let layer = &self.layers[if tz < 0.5 { lo } else { hi }];
            let u = 1.0 / layer.members.len() as f32;
            let s = size.clamp(0.0, 1.0);
            let mut p: Vec<f32> = out.iter().map(|g| (1.0 - s) * g * g).collect();
            for &m in &layer.members {
                p[m] += s * u;
            }
            for (g, p) in out.iter_mut().zip(p) {
                *g = p.sqrt();
            }
        }
        // Normalise power to 1 (numerical safety).
        let e: f32 = out.iter().map(|g| g * g).sum::<f32>().sqrt();
        if e > 0.0 {
            out.iter_mut().for_each(|g| *g /= e);
        }
    }

    pub fn gains_vec(&self, pos: Vec3, size: f32) -> Vec<f32> {
        let mut g = vec![0.0; self.channels];
        self.gains(pos, size, &mut g);
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rh() -> Layout {
        atmosify_core::RoomProfile::living_room().live_layout()
    }

    #[test]
    fn speaker_positions_are_discrete() {
        for layout in [rh(), Layout::builtin("7.1.4").unwrap(), Layout::builtin("2.0").unwrap()] {
            let p = Panner::new(&layout);
            for (i, s) in layout.speakers.iter().enumerate().filter(|(_, s)| !s.lfe) {
                let g = p.gains_vec(s.pos, 0.0);
                assert!((g[i] - 1.0).abs() < 1e-5, "{} {}: {g:?}", layout.id, s.label);
            }
        }
    }

    #[test]
    fn front_high_folds_to_ear_level_on_rh() {
        let layout = rh();
        let p = Panner::new(&layout);
        let g = p.gains_vec(Vec3::new(-1.0, 1.0, 0.7), 0.0);
        assert!((g[layout.index_of("L").unwrap()] - 1.0).abs() < 1e-5, "{g:?}");
        // Overhead centre lifts to the rear heights.
        let g = p.gains_vec(Vec3::new(-1.0, 0.0, 0.7), 0.0);
        assert!(g[layout.index_of("Lrh").unwrap()] > 0.9, "{g:?}");
    }

    #[test]
    fn stereo_folds_everything_to_lr() {
        let layout = Layout::builtin("2.0").unwrap();
        let p = Panner::new(&layout);
        let g = p.gains_vec(Vec3::new(0.0, -1.0, 1.0), 0.0);
        assert!((g[0] - g[1]).abs() < 1e-5 && (g[0] * g[0] + g[1] * g[1] - 1.0).abs() < 1e-5);
    }
}
