//! The single parametric placement engine (DESIGN §9, D10) and the Classic Matrix reference
//! engine. Parameters + layers → [`Scene`].
//!
//! Invariant: **Immersion 0 is the identity** (every layer at its original L/R position, every
//! send at zero), so rendering reproduces the input exactly (§8.1, CI null test).
//!
//! Phase-1 mechanics implemented here (§9.4): azimuth warp of the direct pan-index slices,
//! front width, center modes, direct elevation, height air, ambience distribution
//! (surround/height share, envelopment, precedence), Mirror, derived LFE.
//! Stems, Director, motion and accents are Phase 2–3 and inert for now.

use atmosify_core::geom::{azimuth_to_xy, db_to_lin, lin_to_db};
use atmosify_core::{AudioObject, EngineKind, Layout, ObjectFx, ParamValues, Role, Scene, Vec3};

use crate::decompose::{K_SLICES, slice_center};

pub struct SceneCtx<'a> {
    /// The resolved (room-positioned) layout being rendered.
    pub layout: &'a Layout,
    pub rate: u32,
    pub len: u64,
}

/// Height speakers of a layout, summarised for placement decisions.
struct Heights {
    rows: Vec<(f32, f32)>, // (y, z)
}

impl Heights {
    fn of(layout: &Layout) -> Heights {
        let mut rows: Vec<(f32, f32)> = vec![];
        for s in layout.speakers.iter().filter(|s| s.is_height()) {
            if !rows.iter().any(|r| (r.0 - s.pos.y).abs() < 0.1) {
                rows.push((s.pos.y, s.pos.z));
            }
        }
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        Heights { rows }
    }

    fn any(&self) -> bool {
        !self.rows.is_empty()
    }

    /// The height row that can carry a lift of content at depth `y` (within 1.0), if any.
    fn cover(&self, y: f32) -> Option<(f32, f32)> {
        self.rows.iter().copied().filter(|r| (r.0 - y).abs() <= 1.0).min_by(|a, b| (a.0 - y).abs().total_cmp(&(b.0 - y).abs()))
    }

    /// Where "overhead" ambience goes: depth 0 clamped to the available rows, at their height.
    fn overhead(&self) -> Option<(f32, f32)> {
        let (lo, hi) = (self.rows.first()?, self.rows.last()?);
        let y = 0f32.clamp(lo.0, hi.0);
        Some((y, lo.1.max(hi.1)))
    }
}

fn level(db: f32) -> f32 {
    // Level knobs bottom out at −40 dB = mute.
    if db <= -40.0 { 0.0 } else { db_to_lin(db) }
}

fn spk_pos(layout: &Layout, label: &str, fallback: Vec3) -> Vec3 {
    layout.index_of(label).map(|i| layout.speakers[i].pos).unwrap_or(fallback)
}

struct Builder {
    objects: Vec<AudioObject>,
    next_link: u32,
}

impl Builder {
    fn push(&mut self, o: AudioObject) {
        if o.first_gain_db() > -120.0 {
            self.objects.push(o);
        }
    }
    fn pair(&mut self, l: AudioObject, r: AudioObject) {
        let id = self.next_link;
        self.next_link += 1;
        self.push(l.linked(id));
        self.push(r.linked(id));
    }
}

fn gdb(lin: f32) -> f32 {
    if lin <= 1e-6 { -240.0 } else { lin_to_db(lin) }
}

pub fn build_scene(ctx: &SceneCtx, p: &ParamValues, engine: EngineKind) -> Scene {
    let objects = match engine {
        EngineKind::Parametric => parametric(ctx, p),
        EngineKind::ClassicMatrix => classic_matrix(ctx, p),
    };
    Scene { rate: ctx.rate, len: ctx.len, objects }
}

fn parametric(ctx: &SceneCtx, p: &ParamValues) -> Vec<AudioObject> {
    let layout = ctx.layout;
    let heights = Heights::of(layout);
    let id_l = spk_pos(layout, "L", Vec3::new(-1.0, 1.0, 0.0));
    let id_r = spk_pos(layout, "R", Vec3::new(1.0, 1.0, 0.0));
    let m = p.f("immersion").clamp(0.0, 1.0);
    let warp = p.f("azimuth_warp");
    let half_w = p.f("front_width") / 2.0;
    let center = p.choice("center");
    let elev = p.f("direct_elevation");
    let sur = level(p.f("surround_level"));
    let hgt = level(p.f("height_level"));
    let air = p.f("height_air");
    let amb = p.f("ambience");
    let share = if heights.any() { p.f("ambience_height_share") } else { 0.0 };
    let env = p.f("envelopment");
    let prec = p.f("precedence_ms");
    let mut b = Builder { objects: vec![], next_link: 0 };

    // ── Low band: pinned to the front pair ─────────────────────────────────────────
    b.pair(
        AudioObject::fixed("Low L", Role::Low, "low", 0, id_l, 0.0),
        AudioObject::fixed("Low R", Role::Low, "low", 1, id_r, 0.0),
    );

    // ── Direct slices: azimuth warp, front width, center mode, elevation, air ───────
    // Slice centre p ∈ [−1, 1] → azimuth ±(W/2 + warp·(170° − W/2)); ±30° is the stereo pair.
    let span = half_w + warp * (170.0 - half_w);
    let spacing = span * 2.0 / (K_SLICES - 1) as f32;
    for k in 0..K_SLICES {
        let pk = slice_center(k);
        let theta = pk * span;
        let half = spacing * 0.25; // each slice keeps a little width
        let (mut tl, mut tr) = {
            let (xl, yl) = azimuth_to_xy(theta - half);
            let (xr, yr) = azimuth_to_xy(theta + half);
            (Vec3::new(xl, yl, 0.0), Vec3::new(xr, yr, 0.0))
        };
        if pk.abs() < 1e-3 {
            let x = match center.as_str() {
                "Phantom" => 1.0,
                "Subtle" => 0.5,
                _ => 0.0, // Focused; Discrete acts as Focused until the vocal stem exists
            };
            tl = Vec3::new(-x, 1.0, 0.0);
            tr = Vec3::new(x, 1.0, 0.0);
        }
        // Direct elevation lifts only where a height row covers this depth.
        let ty = (tl.y + tr.y) / 2.0;
        let cover = heights.cover(ty);
        if let Some((_, hz)) = cover {
            tl.z = (elev * 2.0).min(1.0) * hz;
            tr.z = tl.z;
        }
        let pl = id_l.lerp(tl, m);
        let pr = id_r.lerp(tr, m);
        b.pair(
            AudioObject::fixed(format!("Direct {k} L"), Role::Direct, &format!("d{k}"), 0, pl, 0.0),
            AudioObject::fixed(format!("Direct {k} R"), Role::Direct, &format!("d{k}"), 1, pr, 0.0),
        );
        // Air (> 8 kHz) of this slice: a share lifts to the heights covering its depth.
        let s = if cover.is_some() { (air * m).clamp(0.0, 1.0) } else { 0.0 };
        let layer = format!("air{k}");
        b.pair(
            AudioObject::fixed(format!("Air {k} L"), Role::Air, &layer, 0, pl, gdb((1.0 - s).sqrt())),
            AudioObject::fixed(format!("Air {k} R"), Role::Air, &layer, 1, pr, gdb((1.0 - s).sqrt())),
        );
        if let (Some((hy, hz)), true) = (cover, s > 0.0) {
            let g = gdb(s.sqrt() * hgt);
            b.pair(
                AudioObject::fixed(format!("Air {k} L ↑"), Role::Air, &layer, 0, Vec3::new(pl.x, hy, hz), g),
                AudioObject::fixed(format!("Air {k} R ↑"), Role::Air, &layer, 1, Vec3::new(pr.x, hy, hz), g),
            );
        }
    }

    // ── Ambience: front share stays, the rest is sent around and above ──────────────
    let a_scale = 1.0 + (amb - 1.0) * m;
    let front = a_scale * (1.0 - 0.5 * m).sqrt();
    let send = a_scale * (0.5 * m).sqrt();
    b.push(AudioObject::fixed("Ambience L", Role::Ambience, "amb", 0, id_l, gdb(front)));
    b.push(AudioObject::fixed("Ambience R", Role::Ambience, "amb", 1, id_r, gdb(front)));
    let send_fx = |seed: u32| ObjectFx { delay_ms: prec, decorrelate: env, decorr_seed: seed, ..Default::default() };
    let gs = send * (1.0 - share).sqrt() * sur;
    let surround_y = -0.5;
    b.push(AudioObject::fixed("Ambience L → S", Role::Ambience, "amb", 0, Vec3::new(-1.0, surround_y, 0.0), gdb(gs)).with_fx(send_fx(1)));
    b.push(AudioObject::fixed("Ambience R → S", Role::Ambience, "amb", 1, Vec3::new(1.0, surround_y, 0.0), gdb(gs)).with_fx(send_fx(2)));
    if let Some((hy, hz)) = heights.overhead() {
        let gh = send * share.sqrt() * hgt;
        b.push(AudioObject::fixed("Ambience L ↑", Role::Ambience, "amb", 0, Vec3::new(-1.0, hy, hz), gdb(gh)).with_fx(send_fx(3)));
        b.push(AudioObject::fixed("Ambience R ↑", Role::Ambience, "amb", 1, Vec3::new(1.0, hy, hz), gdb(gh)).with_fx(send_fx(4)));
    }

    // ── Mirror: the front stage copied to the surrounds ─────────────────────────────
    let mirror = p.f("mirror_amount") * m;
    if mirror > 0.0 {
        let mode = p.choice("mirror_mode");
        let fx = |seed: u32| -> ObjectFx {
            match mode.as_str() {
                "identical" => ObjectFx::default(),
                "haas" => ObjectFx { delay_ms: 15.0, ..Default::default() },
                "ambience-only" => ObjectFx { decorrelate: 1.0, decorr_seed: seed, delay_ms: 8.0, ..Default::default() },
                _ => ObjectFx { decorrelate: 1.0, decorr_seed: seed, ..Default::default() },
            }
        };
        let layer = if mode == "ambience-only" { "amb" } else { "direct" };
        let g = gdb(mirror * sur);
        b.push(AudioObject::fixed("Mirror L", Role::Mirror, layer, 0, Vec3::new(-1.0, surround_y, 0.0), g).with_fx(fx(5)));
        b.push(AudioObject::fixed("Mirror R", Role::Mirror, layer, 1, Vec3::new(1.0, surround_y, 0.0), g).with_fx(fx(6)));
    }

    // ── Derived LFE ────────────────────────────────────────────────────────────────
    lfe(&mut b, p, m, layout);
    b.objects
}

/// Derived LFE: the pinned low band, summed. `lfe_level` is relative to the mains *as
/// reproduced*; the AVR plays the LFE channel +10 dB, so the channel is written 10 dB lower.
fn lfe(b: &mut Builder, p: &ParamValues, m: f32, layout: &Layout) {
    if p.choice("lfe") != "Derived" || m <= 0.0 || layout.lfe_index().is_none() {
        return;
    }
    let g = gdb(0.5 * m * db_to_lin(p.f("lfe_level") - 10.0));
    let fx = ObjectFx { lfe_only: true, lpf_hz: Some(120.0), ..Default::default() };
    b.push(AudioObject::fixed("LFE ← L", Role::Lfe, "low", 0, Vec3::default(), g).with_fx(fx.clone()));
    b.push(AudioObject::fixed("LFE ← R", Role::Lfe, "low", 1, Vec3::default(), g).with_fx(fx));
}

/// Pro Logic II–style passive matrix (§9.4): C = g·(L+R); S = BPF(100 Hz–7 kHz)·(L−R),
/// delayed ~15 ms, + to Ls, − to Rs; part of S optionally to the heights.
fn classic_matrix(ctx: &SceneCtx, p: &ParamValues) -> Vec<AudioObject> {
    let layout = ctx.layout;
    let heights = Heights::of(layout);
    let m = p.f("immersion").clamp(0.0, 1.0);
    let id_l = spk_pos(layout, "L", Vec3::new(-1.0, 1.0, 0.0));
    let id_r = spk_pos(layout, "R", Vec3::new(1.0, 1.0, 0.0));
    let c = spk_pos(layout, "C", Vec3::new(0.0, 1.0, 0.0));
    let sur = level(p.f("surround_level"));
    let hgt = level(p.f("height_level"));
    let share = if heights.any() { p.f("ambience_height_share") * 0.5 } else { 0.0 };
    let mut b = Builder { objects: vec![], next_link: 0 };
    b.push(AudioObject::fixed("Matrix L", Role::Matrix, "orig", 0, id_l, 0.0));
    b.push(AudioObject::fixed("Matrix R", Role::Matrix, "orig", 1, id_r, 0.0));
    if layout.index_of("C").is_some() {
        let gc = gdb(0.5 * m);
        b.push(AudioObject::fixed("Matrix C ← L", Role::Matrix, "orig", 0, c, gc));
        b.push(AudioObject::fixed("Matrix C ← R", Role::Matrix, "orig", 1, c, gc));
    }
    let s = std::f32::consts::FRAC_1_SQRT_2 * m;
    let bp = |invert: bool| ObjectFx { hpf_hz: Some(100.0), lpf_hz: Some(7000.0), delay_ms: 15.0, invert, ..Default::default() };
    let mut sends = vec![(Vec3::new(-1.0, -0.5, 0.0), 1.0f32, s * (1.0 - share).sqrt() * sur, "S"), (Vec3::new(1.0, -0.5, 0.0), -1.0, s * (1.0 - share).sqrt() * sur, "S")];
    if let Some((hy, hz)) = heights.overhead() {
        sends.push((Vec3::new(-1.0, hy, hz), 1.0, s * share.sqrt() * hgt, "H"));
        sends.push((Vec3::new(1.0, hy, hz), -1.0, s * share.sqrt() * hgt, "H"));
    }
    for (pos, sign, g, tag) in sends {
        let side = if pos.x < 0.0 { "L" } else { "R" };
        // S·sign = sign·(L − R)
        b.push(AudioObject::fixed(format!("Matrix {tag}{side} ← L"), Role::Matrix, "orig", 0, pos, gdb(g)).with_fx(bp(sign < 0.0)));
        b.push(AudioObject::fixed(format!("Matrix {tag}{side} ← R"), Role::Matrix, "orig", 1, pos, gdb(g)).with_fx(bp(sign > 0.0)));
    }
    lfe(&mut b, p, m, layout);
    b.objects
}
