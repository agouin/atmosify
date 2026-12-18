//! The single parametric placement engine (DESIGN §9, D10) and the Classic Matrix reference
//! engine. Parameters + layers → [`Scene`].
//!
//! Invariant: **Immersion 0 is the identity** (every layer at its original L/R position, every
//! send at zero), so rendering reproduces the input exactly (§8.1, CI null test). This holds for
//! the DSP-only and the stem layer sets alike.
//!
//! - **DSP-only (Phase 1)**: azimuth warp of the direct pan-index slices, front width, center
//!   modes, direct elevation, height air, ambience distribution (surround/height share,
//!   envelopment, precedence), Mirror, derived LFE.
//! - **Stems (Phase 2, §8.4, §9.4)**: the same mechanics per stem, plus pinning (lead vocal,
//!   bass, kick/snare), stem anchor (spill at the original position), Discrete center (the
//!   vocal stem to C), lifts (vocal reverb, cymbals, pads → heights), de-essed vocal sends, a
//!   Mirror of the instruments only, and element accents (stem activity, cymbal crashes).
//! - Per-layer overrides (gain, mute/solo, filters, delay, decorrelation, size; with stems also
//!   position/width and anchor) apply to object groups.
//! - **Sections (Phase 3)**: the Director (`director`) builds the static scene once per section
//!   state and merges them into automation with tempo-synced motion; section and event accents
//!   ride on top, for the stem and the DSP-only layer sets alike.

use std::collections::BTreeMap;

use atmosify_core::analysis::{Analysis, Event};
use atmosify_core::geom::{azimuth_to_xy, db_to_lin, lin_to_db};
use atmosify_core::{Accent, AudioObject, EngineKind, Layout, ObjectBlock, ObjectFx, Overrides, ParamValues, Role, Scene, Vec3};

use crate::decompose::{K_SLICES, SplitSpec, StemsInfo, slice_center, slice_center_of};
use crate::stems::{Activity, is_instrument};

/// What the stems do over time, for element accents.
#[derive(Clone, Debug, Default)]
pub struct Cues {
    pub activity: BTreeMap<String, Activity>,
    pub events: Vec<Event>,
}

pub struct SceneCtx<'a> {
    /// The resolved (room-positioned) layout being rendered.
    pub layout: &'a Layout,
    pub rate: u32,
    pub len: u64,
    /// Present when the layer set is stem-based.
    pub stems: Option<&'a StemsInfo>,
    pub cues: Option<&'a Cues>,
    pub overrides: &'a Overrides,
    pub accents: &'a [Accent],
    /// The song's structure (sections, beats, events) for the Director and section accents.
    pub analysis: Option<&'a Analysis>,
}

static NO_OVERRIDES: std::sync::LazyLock<Overrides> = std::sync::LazyLock::new(Overrides::default);

impl<'a> SceneCtx<'a> {
    /// A context for the DSP-only layer set, with no overrides or accents.
    pub fn new(layout: &'a Layout, rate: u32, len: u64) -> SceneCtx<'a> {
        SceneCtx { layout, rate, len, stems: None, cues: None, overrides: &NO_OVERRIDES, accents: &[], analysis: None }
    }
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

    /// The frontmost row, if it is in front of the listener.
    fn front(&self) -> Option<(f32, f32)> {
        self.rows.last().copied().filter(|r| r.0 > 0.0)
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
    fn new() -> Builder {
        Builder { objects: vec![], next_link: 0 }
    }
    fn push(&mut self, o: AudioObject) {
        if !o.silent() {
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

/// Warped azimuths past the side walls (±90°) are compressed into the rear corners (±135°):
/// ±170° → ±135°, and nothing crosses ±180°. Without this, a full warp puts hard-left and
/// hard-right content side by side behind the listener (left-right order lost, both played by
/// both surrounds). Azimuths within ±90° are unchanged.
pub fn wrap_az(theta: f32) -> f32 {
    let a = theta.abs();
    let a = if a <= 90.0 { a } else { (90.0 + (a - 90.0) * 45.0 / 80.0).min(135.0) };
    a.copysign(theta)
}

/// Positions of a slice's L/R channels, `half` degrees either side of `theta`, after the wrap.
fn slice_pair(theta: f32, half: f32) -> (Vec3, Vec3) {
    let (xl, yl) = azimuth_to_xy(wrap_az(theta - half));
    let (xr, yr) = azimuth_to_xy(wrap_az(theta + half));
    (Vec3::new(xl, yl, 0.0), Vec3::new(xr, yr, 0.0))
}

fn gdb(lin: f32) -> f32 {
    if lin <= 1e-6 { -240.0 } else { lin_to_db(lin) }
}

fn dist(a: Vec3, b: Vec3) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

pub fn build_scene(ctx: &SceneCtx, p: &ParamValues, engine: EngineKind) -> Scene {
    let stems = ctx.stems.filter(|_| p.b("use_stems"));
    let base = |q: &ParamValues| -> Vec<AudioObject> {
        match (engine, stems) {
            (EngineKind::ClassicMatrix, _) => classic_matrix(ctx, q),
            (EngineKind::Parametric, Some(info)) => parametric_stems(ctx, q, info),
            (EngineKind::Parametric, None) => parametric(ctx, q),
        }
    };
    let mut objects = match (engine, crate::director::plan(ctx, p)) {
        (EngineKind::Parametric, Some(plan)) => crate::director::direct(ctx, p, &plan, &base),
        _ => base(p),
    };
    if engine == EngineKind::Parametric && p.b("accents") {
        accents(ctx, p, stems.is_some(), &mut objects);
    }
    apply_overrides(ctx.overrides, &mut objects);
    Scene { rate: ctx.rate, len: ctx.len, objects }
}

/// The original front pair (L/R speaker positions of the layout).
fn front_pair(layout: &Layout) -> (Vec3, Vec3) {
    (spk_pos(layout, "L", Vec3::new(-1.0, 1.0, 0.0)), spk_pos(layout, "R", Vec3::new(1.0, 1.0, 0.0)))
}

/// Where the center slice goes for a Center mode (Discrete acts as Focused here).
fn center_x(center: &str) -> f32 {
    match center {
        "Phantom" => 1.0,
        "Subtle" => 0.5,
        _ => 0.0,
    }
}

fn parametric(ctx: &SceneCtx, p: &ParamValues) -> Vec<AudioObject> {
    let layout = ctx.layout;
    let heights = Heights::of(layout);
    let (id_l, id_r) = front_pair(layout);
    let m = p.f("immersion").clamp(0.0, 1.0);
    let warp = p.f("azimuth_warp");
    let half_w = p.f("front_width") / 2.0;
    let center = p.choice("center");
    let elev = p.f("direct_elevation");
    let hgt = level(p.f("height_level"));
    let air = p.f("height_air");
    let mut b = Builder::new();

    // ── Low band: pinned to the front pair ─────────────────────────────────────────
    b.pair(
        AudioObject::fixed("Low L", Role::Low, "low", 0, id_l, 0.0).in_group("low"),
        AudioObject::fixed("Low R", Role::Low, "low", 1, id_r, 0.0).in_group("low"),
    );

    // ── Direct slices: azimuth warp, front width, center mode, elevation, air ───────
    // Slice centre p ∈ [−1, 1] → azimuth ±(W/2 + warp·(170° − W/2)); ±30° is the stereo pair.
    let span = half_w + warp * (170.0 - half_w);
    let spacing = span * 2.0 / (K_SLICES - 1) as f32;
    for k in 0..K_SLICES {
        let pk = slice_center(k);
        let theta = pk * span;
        let half = spacing * 0.25; // each slice keeps a little width
        let (mut tl, mut tr) = slice_pair(theta, half);
        if pk.abs() < 1e-3 {
            let x = center_x(&center);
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
            AudioObject::fixed(format!("Direct {k} L"), Role::Direct, &format!("d{k}"), 0, pl, 0.0).in_group("direct"),
            AudioObject::fixed(format!("Direct {k} R"), Role::Direct, &format!("d{k}"), 1, pr, 0.0).in_group("direct"),
        );
        // Air (> 8 kHz) of this slice: a share lifts to the heights covering its depth.
        let s = if cover.is_some() { (air * m).clamp(0.0, 1.0) } else { 0.0 };
        let layer = format!("air{k}");
        b.pair(
            AudioObject::fixed(format!("Air {k} L"), Role::Air, &layer, 0, pl, gdb((1.0 - s).sqrt())).in_group("air"),
            AudioObject::fixed(format!("Air {k} R"), Role::Air, &layer, 1, pr, gdb((1.0 - s).sqrt())).in_group("air"),
        );
        if let (Some((hy, hz)), true) = (cover, s > 0.0) {
            let g = gdb(s.sqrt() * hgt);
            b.pair(
                AudioObject::fixed(format!("Air {k} L ↑"), Role::Air, &layer, 0, Vec3::new(pl.x, hy, hz), g).in_group("air"),
                AudioObject::fixed(format!("Air {k} R ↑"), Role::Air, &layer, 1, Vec3::new(pr.x, hy, hz), g).in_group("air"),
            );
        }
    }

    ambience(&mut b, ctx, p, "amb", "ambience", "Ambience", p.f("ambience_height_share"), 0.0, 1);
    mirror(&mut b, p, m, "ambience");
    lfe(&mut b, p, m, layout, "low");
    b.objects
}

/// Ambience of one layer: the front share stays on the front pair, the rest is sent to the
/// surrounds and heights, decorrelated (envelopment) and delayed (precedence).
#[allow(clippy::too_many_arguments)]
fn ambience(b: &mut Builder, ctx: &SceneCtx, p: &ParamValues, layer: &str, group: &str, label: &str, height_share: f32, deess: f32, seed0: u32) {
    let heights = Heights::of(ctx.layout);
    let (id_l, id_r) = front_pair(ctx.layout);
    let m = p.f("immersion").clamp(0.0, 1.0);
    let a_scale = 1.0 + (p.f("ambience") - 1.0) * m;
    let share = if heights.any() { height_share.clamp(0.0, 1.0) } else { 0.0 };
    let (sur, hgt) = (level(p.f("surround_level")), level(p.f("height_level")));
    let front = a_scale * (1.0 - 0.5 * m).sqrt();
    let send = a_scale * (0.5 * m).sqrt();
    b.push(AudioObject::fixed(format!("{label} L"), Role::Ambience, layer, 0, id_l, gdb(front)).in_group(group));
    b.push(AudioObject::fixed(format!("{label} R"), Role::Ambience, layer, 1, id_r, gdb(front)).in_group(group));
    let send_fx = |seed: u32| ObjectFx { delay_ms: p.f("precedence_ms"), decorrelate: p.f("envelopment"), decorr_seed: seed, deess, ..Default::default() };
    let gs = send * (1.0 - share).sqrt() * sur;
    let surround_y = -0.5;
    b.push(AudioObject::fixed(format!("{label} L → S"), Role::Ambience, layer, 0, Vec3::new(-1.0, surround_y, 0.0), gdb(gs)).with_fx(send_fx(seed0)).in_group(group));
    b.push(AudioObject::fixed(format!("{label} R → S"), Role::Ambience, layer, 1, Vec3::new(1.0, surround_y, 0.0), gdb(gs)).with_fx(send_fx(seed0 + 1)).in_group(group));
    if let Some((hy, hz)) = heights.overhead() {
        let gh = send * share.sqrt() * hgt;
        b.push(AudioObject::fixed(format!("{label} L ↑"), Role::Ambience, layer, 0, Vec3::new(-1.0, hy, hz), gdb(gh)).with_fx(send_fx(seed0 + 2)).in_group(group));
        b.push(AudioObject::fixed(format!("{label} R ↑"), Role::Ambience, layer, 1, Vec3::new(1.0, hy, hz), gdb(gh)).with_fx(send_fx(seed0 + 3)).in_group(group));
    }
}

/// Mirror: the `direct` layer (the whole front stage, or with stems the instruments only)
/// copied to the surrounds.
fn mirror(b: &mut Builder, p: &ParamValues, m: f32, amb_layer_group: &str) {
    let mirror = p.f("mirror_amount") * m;
    if mirror <= 0.0 {
        return;
    }
    let sur = level(p.f("surround_level"));
    let mode = p.choice("mirror_mode");
    let fx = |seed: u32| -> ObjectFx {
        match mode.as_str() {
            "identical" => ObjectFx::default(),
            "haas" => ObjectFx { delay_ms: 15.0, ..Default::default() },
            "ambience-only" => ObjectFx { decorrelate: 1.0, decorr_seed: seed, delay_ms: 8.0, ..Default::default() },
            _ => ObjectFx { decorrelate: 1.0, decorr_seed: seed, ..Default::default() },
        }
    };
    let layer = if mode == "ambience-only" { if amb_layer_group == "ambience" { "amb" } else { "other.amb" } } else { "direct" };
    let g = gdb(mirror * sur);
    b.push(AudioObject::fixed("Mirror L", Role::Mirror, layer, 0, Vec3::new(-1.0, -0.5, 0.0), g).with_fx(fx(5)).in_group("mirror"));
    b.push(AudioObject::fixed("Mirror R", Role::Mirror, layer, 1, Vec3::new(1.0, -0.5, 0.0), g).with_fx(fx(6)).in_group("mirror"));
}

/// Derived LFE: the low band, summed. `lfe_level` is relative to the mains *as reproduced*; the
/// AVR plays the LFE channel +10 dB, so the channel is written 10 dB lower.
fn lfe(b: &mut Builder, p: &ParamValues, m: f32, layout: &Layout, layer: &str) {
    if p.choice("lfe") != "Derived" || m <= 0.0 || layout.lfe_index().is_none() {
        return;
    }
    let g = gdb(0.5 * m * db_to_lin(p.f("lfe_level") - 10.0));
    let fx = ObjectFx { lfe_only: true, lpf_hz: Some(120.0), ..Default::default() };
    b.push(AudioObject::fixed("LFE ← L", Role::Lfe, layer, 0, Vec3::default(), g).with_fx(fx.clone()).in_group("lfe"));
    b.push(AudioObject::fixed("LFE ← R", Role::Lfe, layer, 1, Vec3::default(), g).with_fx(fx).in_group("lfe"));
}

/// Anchor/spill gains for a layer moved a distance `d` with anchor share `a`: power-complementary
/// when the two copies are far apart, amplitude-complementary as they coincide (no +3 dB bump).
fn spill_gains(a: f32, d: f32) -> (f32, f32) {
    let w = {
        let t = (d / 0.6).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let (a, z) = (a.clamp(0.0, 1.0), 1.0 - a.clamp(0.0, 1.0));
    (a.sqrt() * w + a * (1.0 - w), z.sqrt() * w + z * (1.0 - w))
}

/// Per-stem behaviour derived from the knobs.
struct StemPlace {
    /// Stem spread zone: the drums keep to the front stage, other instruments to the sides/rear.
    zone: Zone,
    pinned: bool,
    center_pinned: bool,
    discrete: bool,
    air_lift: f32,
    pad_lift: f32,
    height_share: f32,
    deess: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone {
    /// Wraps like the DSP-only stage (vocals, bass, or Stem spread 0).
    Shared,
    Front,
    Around,
}

fn stem_place(name: &str, p: &ParamValues, center: &str) -> StemPlace {
    let share = p.f("ambience_height_share");
    let vocal = name == "vocals";
    StemPlace {
        zone: match name {
            _ if p.f("stem_spread") <= 0.0 => Zone::Shared,
            "drums" => Zone::Front,
            n if is_instrument(n) => Zone::Around,
            _ => Zone::Shared,
        },
        pinned: (vocal && p.b("pin_vocals")) || (name == "bass" && p.b("pin_bass")),
        center_pinned: name == "drums" && (p.b("pin_kick") || p.b("pin_snare")),
        discrete: vocal && center == "Discrete",
        air_lift: if name == "drums" { p.f("lift_cymbals") } else { p.f("height_air") },
        pad_lift: p.f("lift_pads"),
        height_share: if vocal { share + (1.0 - share) * p.f("lift_vocal_reverb") } else { share },
        deess: if vocal && p.b("deesser") { 0.8 } else { 0.0 },
    }
}

fn parametric_stems(ctx: &SceneCtx, p: &ParamValues, info: &StemsInfo) -> Vec<AudioObject> {
    let layout = ctx.layout;
    let heights = Heights::of(layout);
    let (id_l, id_r) = front_pair(layout);
    let m = p.f("immersion").clamp(0.0, 1.0);
    let warp = p.f("azimuth_warp");
    let half_w = p.f("front_width") / 2.0;
    let center = p.choice("center");
    let elev = p.f("direct_elevation");
    let hgt = level(p.f("height_level"));
    let spread = p.f("stem_spread").clamp(0.0, 1.0);
    let mut b = Builder::new();
    let mut seed = 100u32;

    for spec in &info.stems {
        let g = spec.name.as_str();
        let label = title(g);
        let sp = stem_place(g, p, &center);
        let ov = ctx.overrides.get(g);
        let anchor = ov.and_then(|o| o.anchor).unwrap_or(p.f("stem_anchor"));
        let pos_override = ov.and_then(|o| o.pos.map(|pos| (pos, o.width)));

        if spec.low {
            b.pair(
                AudioObject::fixed(format!("{label} low L"), Role::Low, &spec.layer("low"), 0, id_l, 0.0).in_group(g),
                AudioObject::fixed(format!("{label} low R"), Role::Low, &spec.layer("low"), 1, id_r, 0.0).in_group(g),
            );
        }

        let k_n = spec.slices;
        let full = half_w + warp * (170.0 - half_w);
        // Stem spread: the front zone narrows toward the front stage; the around zone starts
        // past it, so the two never share a direction.
        let (inner, span) = match sp.zone {
            Zone::Shared => (0.0, full),
            Zone::Front => (0.0, full + (half_w - full) * spread),
            Zone::Around => (half_w * spread, full.max(135.0 * spread)),
        };
        for k in 0..k_n {
            let pk = slice_center_of(k, k_n);
            let is_center = pk.abs() < 1e-3;
            let pinned = sp.pinned || (is_center && sp.center_pinned);
            // Target positions of the slice's L/R channels.
            let (mut tl, mut tr) = if let Some((pos, w)) = pos_override {
                (Vec3::new((pos.x - w / 2.0).clamp(-1.0, 1.0), pos.y, pos.z), Vec3::new((pos.x + w / 2.0).clamp(-1.0, 1.0), pos.y, pos.z))
            } else if sp.discrete {
                let c = Vec3::new(0.0, 1.0, 0.0);
                (c, c)
            } else if pinned && g == "bass" {
                (id_l, id_r) // a pinned bass stays on the front pair, like the low band
            } else if is_center {
                let x = center_x(&center);
                (Vec3::new(-x, 1.0, 0.0), Vec3::new(x, 1.0, 0.0))
            } else {
                // Pinned slices keep their stereo position; others warp and widen.
                let (a0, s) = if pinned { (0.0, 30.0) } else { (inner, span) };
                let theta = pk.signum() * (a0 + pk.abs() * (s - a0));
                let half = (s - a0) * 2.0 / (k_n - 1).max(1) as f32 * 0.25;
                slice_pair(theta, half)
            };
            let cover = heights.cover((tl.y + tr.y) / 2.0);
            if !pinned
                && pos_override.is_none()
                && let Some((_, hz)) = cover
            {
                // Around-zone centre content goes up toward the front heights, out of the way of
                // the vocal and the kit in C.
                let e = if is_center && sp.zone == Zone::Around { elev.max(0.5 * spread) } else { elev };
                tl.z = (e * 2.0).min(1.0) * hz;
                tr.z = tl.z;
            }
            let (pl, pr) = (id_l.lerp(tl, m), id_r.lerp(tr, m));
            let moved = dist(pl, id_l).max(dist(pr, id_r));
            let spill = if pinned || moved < 1e-4 { 0.0 } else { anchor };
            let (ga, gm) = spill_gains(spill, moved);
            // Emits the moved pair (and its anchor spill) of one part of this slice.
            let place = |b: &mut Builder, part: &str, role: Role, lift: Option<(f32, Option<(f32, f32)>)>| {
                let layer = spec.layer(part);
                let lift_s = lift.and_then(|(s, row)| row.map(|r| ((s * m).clamp(0.0, 1.0), r))).filter(|(s, _)| *s > 0.0);
                let keep = lift_s.map_or(1.0, |(s, _)| (1.0 - s).sqrt());
                let tag = format!("{label} {part}");
                b.pair(
                    AudioObject::fixed(format!("{tag} L"), role, &layer, 0, pl, gdb(gm * keep)).in_group(g),
                    AudioObject::fixed(format!("{tag} R"), role, &layer, 1, pr, gdb(gm * keep)).in_group(g),
                );
                if spill > 0.0 {
                    b.pair(
                        AudioObject::fixed(format!("{tag} L ⚓"), role, &layer, 0, id_l, gdb(ga * keep)).in_group(g),
                        AudioObject::fixed(format!("{tag} R ⚓"), role, &layer, 1, id_r, gdb(ga * keep)).in_group(g),
                    );
                }
                if let Some((s, (hy, hz))) = lift_s {
                    let gl = gdb(s.sqrt() * hgt);
                    b.pair(
                        AudioObject::fixed(format!("{tag} L ↑"), role, &layer, 0, Vec3::new(pl.x, hy, hz), gl).in_group(g),
                        AudioObject::fixed(format!("{tag} R ↑"), role, &layer, 1, Vec3::new(pr.x, hy, hz), gl).in_group(g),
                    );
                }
            };
            place(&mut b, &format!("d{k}"), Role::Direct, None);
            if spec.harmonic {
                let row = heights.cover((pl.y + pr.y) / 2.0).or(heights.overhead());
                place(&mut b, &format!("p{k}"), Role::Pad, (pos_override.is_none()).then_some((sp.pad_lift, row)));
            }
            if spec.air_hz.is_some() {
                place(&mut b, &format!("air{k}"), Role::Air, (pos_override.is_none()).then_some((sp.air_lift, heights.cover((pl.y + pr.y) / 2.0))));
            }
        }

        if spec.amb {
            ambience(&mut b, ctx, p, &spec.layer("amb"), g, &format!("{label} amb"), sp.height_share, sp.deess, seed);
            seed += 4;
        }
    }

    b.pair(
        AudioObject::fixed("Residual L", Role::Residual, "residual", 0, id_l, 0.0).in_group("residual"),
        AudioObject::fixed("Residual R", Role::Residual, "residual", 1, id_r, 0.0).in_group("residual"),
    );
    mirror(&mut b, p, m, "stems");
    lfe(&mut b, p, m, layout, "orig");
    b.objects
}

fn title(stem: &str) -> String {
    let mut c = stem.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Time windows `[t0, t1)` (seconds) in which an accent's trigger holds. Section windows open
/// `fade` early and close `release` early, so the accent lands on the section's first downbeat
/// and is gone by the next one.
fn windows(when: &atmosify_core::accents::When, cues: &Cues, analysis: Option<&Analysis>, dur_s: f64, fade: f64, release: f64) -> Vec<(f64, f64)> {
    if when.needs_sections() {
        let Some(a) = analysis else { return vec![] };
        let mut out: Vec<(f64, f64)> = vec![];
        for s in a.sections.iter().filter(|s| when.matches_section(s.label.id())) {
            let t0 = (s.start_s - fade).max(0.0);
            let t1 = if s.end_s - release > s.start_s { s.end_s - release } else { s.end_s };
            match out.last_mut() {
                Some(last) if t0 <= last.1 + release + 1e-6 => last.1 = t1,
                _ => out.push((t0, t1)),
            }
        }
        return out;
    }
    if let Some(kind) = &when.event {
        return cues.events.iter().filter(|e| &e.kind == kind).map(|e| (e.time_s, (e.time_s + 0.05).min(dur_s))).collect();
    }
    let Some(stem) = &when.stem else { return vec![] };
    let Some(act) = cues.activity.get(stem) else { return vec![] };
    let want = when.active.unwrap_or(true);
    let min = when.min_s.unwrap_or(0.0) as f64;
    let mut out = vec![];
    let mut start: Option<f64> = None;
    for (i, _) in act.db.iter().enumerate() {
        let t = i as f64 * act.hop_s as f64;
        let on = act.active_at(t) == want;
        match (on, start) {
            (true, None) => start = Some(t),
            (false, Some(s)) => {
                if t - s >= min {
                    out.push((s, t));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start
        && dur_s - s >= min
    {
        out.push((s, dur_s));
    }
    out
}

/// Split `blocks` at sample `t` (a block starting there keeps the rest). Inside a glide, the
/// first part ends where the glide would be at `t`.
fn split_at(blocks: &mut Vec<ObjectBlock>, t: u64) {
    let i = blocks.partition_point(|b| b.start <= t).saturating_sub(1);
    let Some(b) = blocks.get(i).cloned() else { return };
    if b.start >= t || t >= b.start.saturating_add(b.dur) {
        return;
    }
    let mut second = b.clone();
    second.start = t;
    second.dur = if b.dur == u64::MAX { u64::MAX } else { b.start + b.dur - t };
    second.interp = 0;
    if i > 0 && b.interp > 0 && t < b.start + b.interp {
        let u = (t - b.start) as f32 / b.interp as f32;
        let (ppos, pdb) = (blocks[i - 1].pos, blocks[i - 1].gain_db);
        let first = &mut blocks[i];
        first.pos = ppos.lerp(b.pos, u);
        let (a, z) = (db_to_lin(pdb), db_to_lin(b.gain_db));
        first.gain_db = gdb(a + (z - a) * u);
        first.interp = t - b.start;
        second.interp = b.start + b.interp - t;
    }
    blocks[i].dur = t - b.start;
    blocks.insert(i + 1, second);
}

/// Add `db` to the gain over sample windows, gliding in over `fade` and out over `release`.
fn duck(blocks: &[ObjectBlock], wins: &[(u64, u64)], db: f32, fade: u64, release: u64) -> Vec<ObjectBlock> {
    let mut out = blocks.to_vec();
    for &(s0, s1) in wins {
        split_at(&mut out, s0);
        split_at(&mut out, s1);
        for b in out.iter_mut().filter(|b| b.start >= s0 && b.start < s1 && b.gain_db > -120.0) {
            b.gain_db += db;
        }
        for b in out.iter_mut() {
            let cap = if b.dur == u64::MAX { u64::MAX } else { b.dur };
            if b.start == s0 {
                b.interp = b.interp.max(fade).min(cap);
            } else if b.start == s1 {
                b.interp = b.interp.max(release).min(cap);
            }
        }
    }
    out
}

/// Accents (§9.5): for each enabled rule, copies (or moves) of the matching layer's objects
/// ride gain automation over the trigger windows. With the DSP-only layers, `X.amb` maps to the
/// ambience, `X.cym`/`X.air` to the air band and `X.direct` to the direct slices.
fn accents(ctx: &SceneCtx, p: &ParamValues, stems: bool, objects: &mut Vec<AudioObject>) {
    let Some(cues) = ctx.cues else { return };
    let m = p.f("immersion").clamp(0.0, 1.0);
    if m <= 0.0 {
        return;
    }
    let heights = Heights::of(ctx.layout);
    let rate = ctx.rate as f64;
    let dur_s = ctx.len as f64 / rate;
    let default_mode = p.choice("accent_mode");
    let hgt = level(p.f("height_level"));
    let mut extra = vec![];
    for acc in ctx.accents.iter().filter(|a| a.enabled) {
        let wins = windows(&acc.when, cues, ctx.analysis, dur_s, acc.fade_s as f64, acc.release_s as f64);
        if wins.is_empty() {
            continue;
        }
        let (stem, part) = acc.layer.split_once('.').unwrap_or((acc.layer.as_str(), "direct"));
        let prefix = if stems {
            match part {
                "cym" | "air" => format!("{stem}.air"),
                "pads" => format!("{stem}.p"),
                "direct" => format!("{stem}.d"),
                other => format!("{stem}.{other}"),
            }
        } else {
            match part {
                "amb" => "amb".to_string(),
                "cym" | "air" => "air".to_string(),
                "direct" => "d".to_string(),
                _ => continue,
            }
        };
        let mode = if acc.mode.is_empty() { default_mode.as_str() } else { acc.mode.as_str() };
        let amount = (acc.amount * m).clamp(0.0, 1.0);
        let sw: Vec<(u64, u64)> = wins
            .iter()
            .map(|&(t0, t1)| (((t0 * rate) as u64).min(ctx.len), ((t1 * rate) as u64).min(ctx.len)))
            .filter(|(a, b)| b > a)
            .collect();
        if sw.is_empty() {
            continue;
        }
        let (fade, release) = ((acc.fade_s as f64 * rate) as u64, (acc.release_s as f64 * rate) as u64);
        // Sources: the layer's objects at home (not lifted, anchored, sent or accent copies).
        let sources: Vec<usize> = (0..objects.len())
            .filter(|&i| {
                let o = &objects[i];
                o.role != Role::Mirror
                    && o.source.layer.starts_with(&prefix)
                    && !o.name.ends_with('⚓')
                    && !o.name.contains('↑')
                    && !o.name.contains("→ S")
                    && !o.name.contains('✦')
            })
            .collect();
        for i in sources {
            let src = objects[i].clone();
            let pos = src.pos_at(sw[0].0);
            let target = match acc.to.as_str() {
                "front_heights" => heights.front(),
                "overhead" => heights.overhead(),
                "surrounds" => Some((-0.5, 0.0)),
                _ => heights.cover(pos.y).or(heights.overhead()),
            };
            let Some((ty, tz)) = target else { continue };
            let to = Vec3::new(if acc.to == "surrounds" { pos.x.signum() } else { pos.x }, ty, tz);
            let mut v = vec![ObjectBlock { start: 0, dur: u64::MAX, pos: to, size: 0.0, gain_db: -240.0, interp: 0 }];
            let mut cursor = 0u64;
            for &(s0, s1) in &sw {
                if s0 < cursor {
                    continue;
                }
                let base_db = src.gain_db_at(s0.max(1) + fade.min(s1 - s0));
                let on_db = if base_db <= -120.0 { -240.0 } else { base_db + gdb(amount.sqrt() * hgt) };
                v.last_mut().unwrap().dur = s0 - v.last().unwrap().start;
                v.push(ObjectBlock { start: s0, dur: s1 - s0, pos: to, size: 0.0, gain_db: on_db, interp: fade.min(s1 - s0) });
                v.push(ObjectBlock { start: s1, dur: u64::MAX, pos: to, size: 0.0, gain_db: -240.0, interp: release });
                cursor = s1;
            }
            for b in v.iter_mut() {
                if b.dur != u64::MAX {
                    b.interp = b.interp.min(b.dur);
                }
            }
            let mut copy = src.clone();
            copy.name = format!("{} ✦ {}", src.name, acc.name);
            copy.link = None;
            copy.blocks = v;
            extra.push(copy);
            if mode == "move" {
                let home = &mut objects[i];
                home.blocks = duck(&home.blocks, &sw, gdb((1.0 - amount).sqrt()), fade, release);
            }
        }
    }
    objects.extend(extra.into_iter().filter(|o| !o.silent()));
}

/// Per-layer overrides (§12): gain, mute/solo, filters, delay, decorrelation, size.
fn apply_overrides(ov: &Overrides, objects: &mut Vec<AudioObject>) {
    if ov.is_empty() {
        return;
    }
    let solo = ov.any_solo();
    objects.retain(|o| {
        let g = ov.get(&o.group);
        !g.is_some_and(|g| g.mute) && (!solo || g.is_some_and(|g| g.solo))
    });
    for o in objects.iter_mut() {
        let Some(g) = ov.get(&o.group) else { continue };
        for b in o.blocks.iter_mut() {
            if b.gain_db > -120.0 {
                b.gain_db += g.gain_db;
            }
            b.size = b.size.max(g.size);
        }
        if g.hpf_hz.is_some() {
            o.fx.hpf_hz = g.hpf_hz;
        }
        if g.lpf_hz.is_some() && !o.fx.lfe_only {
            o.fx.lpf_hz = g.lpf_hz;
        }
        o.fx.delay_ms += g.delay_ms;
        if g.decorrelate > o.fx.decorrelate {
            o.fx.decorrelate = g.decorrelate;
            if o.fx.decorr_seed == 0 {
                o.fx.decorr_seed = 7919 + o.source.channel as u32 + o.group.len() as u32 * 31;
            }
        }
    }
}

/// Pro Logic II–style passive matrix (§9.4): C = g·(L+R); S = BPF(100 Hz–7 kHz)·(L−R),
/// delayed ~15 ms, + to Ls, − to Rs; part of S optionally to the heights.
fn classic_matrix(ctx: &SceneCtx, p: &ParamValues) -> Vec<AudioObject> {
    let layout = ctx.layout;
    let heights = Heights::of(layout);
    let m = p.f("immersion").clamp(0.0, 1.0);
    let (id_l, id_r) = front_pair(layout);
    let c = spk_pos(layout, "C", Vec3::new(0.0, 1.0, 0.0));
    let sur = level(p.f("surround_level"));
    let hgt = level(p.f("height_level"));
    let share = if heights.any() { p.f("ambience_height_share") * 0.5 } else { 0.0 };
    let mut b = Builder::new();
    b.push(AudioObject::fixed("Matrix L", Role::Matrix, "orig", 0, id_l, 0.0).in_group("matrix"));
    b.push(AudioObject::fixed("Matrix R", Role::Matrix, "orig", 1, id_r, 0.0).in_group("matrix"));
    if layout.index_of("C").is_some() {
        let gc = gdb(0.5 * m);
        b.push(AudioObject::fixed("Matrix C ← L", Role::Matrix, "orig", 0, c, gc).in_group("matrix"));
        b.push(AudioObject::fixed("Matrix C ← R", Role::Matrix, "orig", 1, c, gc).in_group("matrix"));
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
        b.push(AudioObject::fixed(format!("Matrix {tag}{side} ← L"), Role::Matrix, "orig", 0, pos, gdb(g)).with_fx(bp(sign < 0.0)).in_group("matrix"));
        b.push(AudioObject::fixed(format!("Matrix {tag}{side} ← R"), Role::Matrix, "orig", 1, pos, gdb(g)).with_fx(bp(sign > 0.0)).in_group("matrix"));
    }
    lfe(&mut b, p, m, layout, "low");
    b.objects
}

/// A stem layout for scene previews without audio (`atmosify scene --stems`).
pub fn preview_stems(names: &[&str]) -> StemsInfo {
    StemsInfo { model: "preview".into(), stems: names.iter().map(|n| crate::stems::spec_for(n)).collect::<Vec<SplitSpec>>(), character: 0.5 }
}

/// Is this stem an instrument (wraps around you, feeds Mirror)?
pub fn instrument(stem: &str) -> bool {
    is_instrument(stem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atmosify_core::PresetLibrary;

    #[test]
    fn spill_is_level_at_any_distance() {
        for a in [0.0f32, 0.1, 0.4, 1.0] {
            let (ga, gm) = spill_gains(a, 0.0);
            assert!((ga + gm - 1.0).abs() < 1e-6, "coincident: amplitude sum {a}");
            let (ga, gm) = spill_gains(a, 2.0);
            assert!((ga * ga + gm * gm - 1.0).abs() < 1e-6, "far: power sum {a}");
        }
    }

    #[test]
    fn stem_scene_has_pinned_vocals_and_lifts() {
        let lib = PresetLibrary::builtin();
        let layout = atmosify_core::RoomProfile::living_room().resolve(&Layout::builtin("5.1.4").unwrap());
        let info = preview_stems(&["drums", "bass", "other", "vocals"]);
        let mut ctx = SceneCtx::new(&layout, 48_000, 48_000);
        ctx.stems = Some(&info);
        let mut p = lib.get("vocal-spotlight").unwrap().resolve();
        p.set("immersion", atmosify_core::Value::Num(1.0));
        let scene = build_scene(&ctx, &p, EngineKind::Parametric);
        // Discrete (at full Immersion): every vocal slice at C.
        let vox: Vec<_> = scene.objects.iter().filter(|o| o.group == "vocals" && o.role == Role::Direct).collect();
        assert!(!vox.is_empty());
        for o in &vox {
            let pos = o.first_pos();
            assert!(pos.x.abs() < 1e-3 && pos.y > 0.99, "{} at {pos:?}", o.name);
        }
        // Vocal reverb fully lifted: no vocal ambience to the surrounds.
        assert!(!scene.objects.iter().any(|o| o.group == "vocals" && o.name.contains("→ S")));
        assert!(scene.objects.iter().any(|o| o.group == "vocals" && o.role == Role::Ambience && o.first_pos().z > 0.3 && o.fx.deess > 0.0));
        // Cymbals lifted on a layout with front heights.
        assert!(scene.objects.iter().any(|o| o.group == "drums" && o.role == Role::Air && o.first_pos().z > 0.3));
    }

    #[test]
    fn full_warp_keeps_left_and_right_apart() {
        assert_eq!(wrap_az(60.0), 60.0);
        assert_eq!(wrap_az(-170.0), -135.0);
        assert_eq!(wrap_az(212.0), 135.0);
        let layout = Layout::builtin("5.1.4").unwrap();
        let info = preview_stems(&["drums", "bass", "other", "vocals"]);
        let mut ctx = SceneCtx::new(&layout, 48_000, 48_000);
        ctx.stems = Some(&info);
        let mut p = PresetLibrary::builtin().balanced().resolve();
        for (k, v) in [("immersion", 1.0), ("azimuth_warp", 1.0), ("stem_anchor", 0.0)] {
            p.set(k, atmosify_core::Value::Num(v));
        }
        let scene = build_scene(&ctx, &p, EngineKind::Parametric);
        // Every channel of a left (right) slice stays on the left (right): nothing crosses behind.
        let outer = |o: &&AudioObject| match o.group.as_str() {
            "drums" => o.name.contains(" d0 ") || o.name.contains(" d2 "),
            "other" => o.name.contains(" d0 ") || o.name.contains(" d4 "),
            _ => false,
        };
        for o in scene.objects.iter().filter(|o| o.role == Role::Direct).filter(outer) {
            let left = o.name.contains(" d0 ");
            let x = o.first_pos().x;
            assert!(if left { x < -0.5 } else { x > 0.5 }, "{} at x = {x}", o.name);
        }
    }

    #[test]
    fn stem_spread_puts_drums_in_front_and_instruments_around() {
        let layout = Layout::builtin("5.1.4").unwrap();
        let info = preview_stems(&["drums", "bass", "other", "vocals"]);
        let mut ctx = SceneCtx::new(&layout, 48_000, 48_000);
        ctx.stems = Some(&info);
        let p = PresetLibrary::builtin().get("max-wow").unwrap().resolve();
        assert_eq!(p.f("stem_spread"), 1.0);
        let scene = build_scene(&ctx, &p, EngineKind::Parametric);
        let direct = |g: &'static str| scene.objects.iter().filter(move |o| o.group == g && o.role == Role::Direct && o.first_gain_db() > -100.0);
        // Drums: a front kit (nothing behind the listener).
        assert!(direct("drums").all(|o| o.first_pos().y > 0.0), "drums behind");
        // Other: off-centre slices at the sides/rear, the centre slice up at the heights.
        for o in direct("other") {
            let pos = o.first_pos();
            if o.name.contains(" d2 ") {
                assert!(pos.z > 0.9, "{} at {pos:?}", o.name);
            } else {
                assert!(pos.y < 0.1, "{} at {pos:?}", o.name);
            }
        }
        // No reverb boost, no Mirror, no anchor spill.
        assert!(!scene.objects.iter().any(|o| o.role == Role::Mirror || o.name.ends_with('⚓')));
        assert_eq!(p.f("ambience"), 1.0);
    }

    #[test]
    fn overrides_mute_solo_and_gain() {
        let layout = Layout::builtin("5.1").unwrap();
        let info = preview_stems(&["drums", "bass", "other", "vocals"]);
        let mut ov = Overrides::default();
        ov.entry("vocals").solo = true;
        ov.entry("vocals").gain_db = -3.0;
        let mut ctx = SceneCtx::new(&layout, 48_000, 48_000);
        ctx.stems = Some(&info);
        ctx.overrides = &ov;
        let scene = build_scene(&ctx, &ParamValues::default().over(&atmosify_core::ParamSchema::get().defaults()), EngineKind::Parametric);
        assert!(scene.objects.iter().all(|o| o.group == "vocals"));
        assert!(scene.objects.iter().any(|o| (o.first_gain_db() + 3.0).abs() < 1e-4));
    }
}
