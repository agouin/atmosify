//! The Director and the motion vocabulary (DESIGN §9.5, Phase 3): the song's sections turn
//! into scene automation.
//!
//! 1. **Plan.** Every section gets a parameter set: the knobs plus its rule's deltas
//!    (`presets/director.toml`, or the timeline's per-section overrides) scaled by *Director
//!    depth*, and a motion type (the rule's first enabled kind) at depth *Motion*. Sections
//!    shorter than 2 bars keep the state before them.
//! 2. **Scenes.** The static engine builds one scene per distinct parameter set. Objects are
//!    matched by name across them; an object missing from a section's scene is silent there.
//! 3. **Automation.** Each object gets blocks per section. A section's state arrives by its
//!    rule's attack: *glide* over *Transition length*, landing on the section's first downbeat;
//!    *ramp* across the section; *hit* at the downbeat (20 ms). Between two static states the
//!    renderer's own block glide does the crossfade; where either side moves, the blend is
//!    sampled (positions linear in the room, gains linear in amplitude).
//! 4. **Motion** (tempo-synced, slew-limited to 2.5 room units/s) moves only *eligible* parts:
//!    direct sound, pads and air of unpinned stems (with no position override), never the low
//!    band, ambience, mirror, anchor spill, residual or LFE. With the DSP-only layers the centre
//!    slice stays put. Orbit and fly-over move one *featured* instrument: the most active
//!    instrument stem other than drums in that section (DSP-only: the outer slices).
//!
//! Excursions scale with the section's Immersion, so Immersion 0 stays the original (null test).

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use atmosify_core::director::{Attack, DirectorRules, MotionKind};
use atmosify_core::geom::{azimuth_to_xy, db_to_lin, lin_to_db, xy_to_azimuth};
use atmosify_core::{AudioObject, Kind, ObjectBlock, ParamSchema, ParamValues, Role, Value, Vec3};

use crate::decompose::{K_SLICES, slice_center_of};
use crate::placement::SceneCtx;
use crate::stems::is_instrument;

static RULES: LazyLock<DirectorRules> = LazyLock::new(DirectorRules::builtin);

/// Room units per second a moving part may travel.
const SLEW: f32 = 2.5;
/// Hit attack (seconds).
const HIT_S: f64 = 0.02;
/// Motion periods, in bars.
const PERIOD_BARS: f64 = 8.0;
const BLOOM_DECAY_BARS: f64 = 1.5;

/// Who moves for orbit / fly-over.
#[derive(Clone, Debug, PartialEq)]
pub enum Featured {
    Group(String),
    /// DSP-only layers: the outer pan slices.
    OuterSlices,
}

#[derive(Clone, Debug)]
pub struct Span {
    pub start: u64,
    pub end: u64,
    pub label: String,
    /// Index into [`Plan::params`].
    pub key: usize,
    pub attack: Attack,
    pub motion: Option<MotionKind>,
    pub featured: Option<Featured>,
    /// Motion depth × this section's Immersion.
    pub k: f32,
    /// Transition into this span: [ts, te).
    pub ts: u64,
    pub te: u64,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub spans: Vec<Span>,
    pub params: Vec<ParamValues>,
    pub rate: f64,
    pub bar_s: f64,
    /// Height of the highest speaker row (0 = no heights).
    pub z_top: f32,
}

/// The knobs plus a rule's deltas at `depth`; `immersion` scaled by the base Immersion up to
/// 50 % so that Immersion 0 stays 0.
pub fn with_deltas(p: &ParamValues, delta: &BTreeMap<String, f32>, depth: f32) -> ParamValues {
    let schema = ParamSchema::get();
    let mut q = p.clone();
    let m = p.f("immersion").clamp(0.0, 1.0);
    for (k, dv) in delta {
        let Some(def) = schema.def(k) else { continue };
        let Kind::Num { min, max, .. } = def.kind else { continue };
        let v = if k == "immersion" { m + depth * dv * (m / 0.5).min(1.0) } else { p.f(k) + depth * dv };
        q.set(def.id, Value::Num(v.clamp(min, max)));
    }
    q
}

fn featured_for(ctx: &SceneCtx, t0: f64, t1: f64) -> Featured {
    let Some(info) = ctx.stems else { return Featured::OuterSlices };
    let candidates: Vec<&str> = info.stems.iter().map(|s| s.name.as_str()).filter(|n| is_instrument(n) && *n != "drums").collect();
    let score = |name: &str| -> f32 {
        let Some(act) = ctx.cues.and_then(|c| c.activity.get(name)) else { return 0.0 };
        let (h0, h1) = ((t0 / act.hop_s as f64) as usize, ((t1 / act.hop_s as f64) as usize).min(act.db.len()));
        if h1 <= h0 {
            return 0.0;
        }
        act.db[h0..h1].iter().map(|v| (v - act.threshold_db).max(0.0)).sum::<f32>() / (h1 - h0) as f32
    };
    match candidates.iter().copied().max_by(|a, b| score(a).total_cmp(&score(b))) {
        Some(n) => Featured::Group(n.to_string()),
        None => Featured::Group(info.stems.iter().find(|s| is_instrument(&s.name)).map_or("drums".into(), |s| s.name.clone())),
    }
}

/// The Director's plan for this song and these knobs, or `None` for a static mix.
pub fn plan(ctx: &SceneCtx, p: &ParamValues) -> Option<Plan> {
    let a = ctx.analysis?;
    if a.sections.is_empty() || ctx.len == 0 {
        return None;
    }
    let depth = p.f("director_depth").clamp(0.0, 1.0);
    let motion = p.f("motion").clamp(0.0, 1.0);
    if depth <= 0.0 && motion <= 0.0 {
        return None;
    }
    let rate = ctx.rate as f64;
    let bar_s = a.bar_s();
    let beat_s = a.beat_s();
    let enabled = |m: MotionKind| m.param_id().is_none_or(|id| p.b(id));
    // Sections shorter than 2 bars keep the state before them.
    let mut secs: Vec<&atmosify_core::Section> = vec![];
    for s in &a.sections {
        let short = a.bars_in(s.start_s, s.end_s) < 2.0 && s.dur() < 2.0 * bar_s;
        if short && !secs.is_empty() {
            continue;
        }
        secs.push(s);
    }
    let mut params: Vec<ParamValues> = vec![p.clone()];
    let mut spans: Vec<Span> = vec![];
    let len = ctx.len;
    for (i, s) in secs.iter().enumerate() {
        let start = if i == 0 { 0 } else { ((s.start_s * rate) as u64).min(len) };
        let end = secs.get(i + 1).map_or(len, |n| ((n.start_s * rate) as u64).min(len));
        if end <= start {
            continue;
        }
        let rule = RULES.effective(s);
        let q = match &rule {
            Some(r) if depth > 0.0 => with_deltas(p, &r.delta, depth),
            _ => p.clone(),
        };
        let key = match params.iter().position(|x| *x == q) {
            Some(k) => k,
            None => {
                params.push(q.clone());
                params.len() - 1
            }
        };
        let kind = rule.as_ref().filter(|_| motion > 0.0).and_then(|r| r.motion_kind(enabled));
        let k = motion * q.f("immersion").clamp(0.0, 1.0);
        let featured = kind.filter(|m| m.featured()).map(|_| featured_for(ctx, s.start_s, s.end_s));
        spans.push(Span {
            start,
            end,
            label: s.label.id().to_string(),
            key,
            attack: rule.map_or(Attack::Glide, |r| r.attack),
            motion: kind.filter(|_| k > 0.0),
            featured,
            k,
            ts: start,
            te: start,
        });
    }
    if spans.is_empty() {
        return None;
    }
    // Transition windows; they never overlap.
    let trans = (p.f("transition_beats").max(0.0) as f64 * beat_s * rate) as u64;
    let n = spans.len();
    for i in 1..n {
        let prev_len = spans[i - 1].end - spans[i - 1].start;
        let (start, end) = (spans[i].start, spans[i].end);
        let (mut ts, te) = match spans[i].attack {
            Attack::Glide => (start.saturating_sub(trans.min(prev_len / 2)), start),
            Attack::Hit => (start, (start + (HIT_S * rate) as u64).min(end)),
            Attack::Ramp => {
                let next_lead = spans.get(i + 1).filter(|s| s.attack == Attack::Glide).map_or(0, |_| trans.min((end - start) / 2));
                (start, (end - next_lead).max(start + 1))
            }
        };
        ts = ts.max(spans[i - 1].te);
        spans[i].ts = ts;
        spans[i].te = te.max(ts + 1);
    }
    let z_top = ctx.layout.speakers.iter().filter(|s| s.is_height()).map(|s| s.pos.z).fold(0f32, f32::max);
    Some(Plan { spans, params, rate, bar_s, z_top })
}

/// What an object is, for motion.
struct Mover {
    eligible: bool,
    outer: bool,
    group: String,
    /// Per-stem drift phase.
    phase: f32,
}

/// Slice index of a layer part (`d3`, `air3`, `p3`, …).
fn slice_of(part: &str) -> Option<usize> {
    let digits: String = part.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    let head = &part[..part.len() - digits.len()];
    if matches!(head, "d" | "air" | "p") { digits.parse().ok() } else { None }
}

fn mover(ctx: &SceneCtx, p: &ParamValues, o: &AudioObject) -> Mover {
    let group = o.group.clone();
    let phase = (group.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 628) as f32 / 100.0;
    let no = Mover { eligible: false, outer: false, group: group.clone(), phase };
    if !matches!(o.role, Role::Direct | Role::Air | Role::Pad) || o.name.ends_with('⚓') || o.fx.lfe_only {
        return no;
    }
    if ctx.overrides.get(&group).is_some_and(|ov| ov.pos.is_some()) {
        return no;
    }
    let (stem, part) = match o.source.layer.split_once('.') {
        Some((s, part)) => (Some(s), part),
        None => (None, o.source.layer.as_str()),
    };
    let Some(k) = slice_of(part) else { return no };
    match (stem, ctx.stems) {
        (Some(stem), Some(info)) => {
            let Some(spec) = info.stems.iter().find(|s| s.name == stem) else { return no };
            let center = spec.slices % 2 == 1 && k == spec.slices / 2;
            let pinned = (stem == "vocals" && p.b("pin_vocals"))
                || (stem == "bass" && p.b("pin_bass"))
                || (stem == "drums" && center && (p.b("pin_kick") || p.b("pin_snare")));
            Mover { eligible: !pinned, outer: slice_center_of(k, spec.slices).abs() >= 0.5, group, phase }
        }
        _ => {
            let pk = slice_center_of(k, K_SLICES);
            Mover { eligible: pk.abs() > 1e-3, outer: pk.abs() >= 0.5, group, phase }
        }
    }
}

fn rotate(pos: Vec3, deg: f32) -> Vec3 {
    let s = pos.x.abs().max(pos.y.abs());
    if s < 1e-4 {
        return pos;
    }
    let mut az = xy_to_azimuth(pos.x, pos.y) + deg;
    while az > 180.0 {
        az -= 360.0;
    }
    while az <= -180.0 {
        az += 360.0;
    }
    let (x, y) = azimuth_to_xy(az);
    Vec3::new(x * s, y * s, pos.z)
}

/// Widen: scale the azimuth away from the front (capped at ±150°).
fn widen(pos: Vec3, factor: f32) -> Vec3 {
    let s = pos.x.abs().max(pos.y.abs());
    if s < 1e-4 {
        return pos;
    }
    let az = xy_to_azimuth(pos.x, pos.y);
    let target = (az * factor).clamp(-150.0, 150.0);
    rotate(pos, target - az)
}

impl Plan {
    fn moves(&self, j: usize, m: &Mover) -> bool {
        let s = &self.spans[j];
        let Some(kind) = s.motion else { return false };
        if !m.eligible {
            return false;
        }
        match (kind.featured(), &s.featured) {
            (false, _) => true,
            (true, Some(Featured::Group(g))) => *g == m.group,
            (true, Some(Featured::OuterSlices)) => m.outer,
            (true, None) => false,
        }
    }

    /// Where motion takes a part whose static position in span `j` is `base`, at sample `t`.
    fn motion_pos(&self, j: usize, m: &Mover, base: Vec3, t: u64) -> Vec3 {
        let s = &self.spans[j];
        let Some(kind) = s.motion else { return base };
        let k = s.k;
        let tr = (t as f64 - s.start as f64) / self.rate; // may be < 0 during a glide-in
        let per = PERIOD_BARS * self.bar_s;
        let ph = std::f64::consts::TAU * tr / per;
        let zt = self.z_top;
        let up = |p: Vec3, amt: f32| Vec3::new(p.x, p.y, p.z + (zt - p.z).max(0.0) * amt.clamp(0.0, 1.0));
        let out = match kind {
            MotionKind::Static => base,
            MotionKind::Drift => {
                let w = (ph + m.phase as f64).sin() as f32;
                let rise = 0.5 - 0.5 * (ph + m.phase as f64).cos() as f32;
                up(rotate(base, 25.0 * k * w), 0.15 * k * rise)
            }
            MotionKind::Orbit => rotate(base, (300.0 * k).min(180.0) * ph.sin() as f32),
            MotionKind::FlyOver => {
                let f = (2.0 * k).min(1.0);
                let phi = std::f32::consts::PI * f * (0.5 - 0.5 * ph.cos() as f32);
                let y = base.y * phi.cos();
                let z = base.z + (zt - base.z).max(0.0) * phi.sin();
                Vec3::new(base.x, y, z)
            }
            MotionKind::Lift => {
                let u = ((t.saturating_sub(s.start)) as f32 / (s.end - s.start).max(1) as f32).clamp(0.0, 1.0);
                up(widen(base, 1.0 + 0.3 * k * u), 0.8 * k * u)
            }
            MotionKind::Bloom => {
                let tb = tr.max(0.0) / self.bar_s;
                let attack = 1.0 - (-tb * 8.0).exp();
                let e = (attack * (-tb / BLOOM_DECAY_BARS).exp()) as f32;
                let e = 0.25 + 0.75 * e / 0.83; // peak ≈ 1, settles at 25 %
                up(widen(base, 1.0 + 0.4 * k * e), 0.5 * k * e)
            }
        };
        out.clamped()
    }
}

#[derive(Clone, Copy)]
struct St {
    pos: Vec3,
    lin: f32,
    size: f32,
}

fn blend(a: St, b: St, w: f32) -> St {
    St { pos: a.pos.lerp(b.pos, w), lin: a.lin + (b.lin - a.lin) * w, size: a.size + (b.size - a.size) * w }
}

/// Build the directed scene objects: `build` makes the static scene for one parameter set.
pub fn direct(ctx: &SceneCtx, p: &ParamValues, plan: &Plan, build: &dyn Fn(&ParamValues) -> Vec<AudioObject>) -> Vec<AudioObject> {
    let scenes: Vec<Vec<AudioObject>> = plan.params.iter().map(build).collect();
    // Union of objects by name, in first-seen order; link ids re-assigned per (scene, link).
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut union: Vec<(AudioObject, Vec<Option<usize>>)> = vec![];
    let mut links: HashMap<(usize, u32), u32> = HashMap::new();
    for (si, sc) in scenes.iter().enumerate() {
        for (oi, o) in sc.iter().enumerate() {
            let u = match index.get(&o.name) {
                Some(&u) => u,
                None => {
                    let mut t = o.clone();
                    t.link = o.link.map(|l| {
                        let next = links.len() as u32;
                        *links.entry((si, l)).or_insert(next)
                    });
                    union.push((t, vec![None; scenes.len()]));
                    index.insert(o.name.clone(), union.len() - 1);
                    union.len() - 1
                }
            };
            union[u].1[si] = Some(oi);
        }
    }
    let step = ((plan.bar_s / 16.0).clamp(0.04, 0.12) * plan.rate) as u64;
    let len = ctx.len;
    let n = plan.spans.len();
    let mut out = Vec::with_capacity(union.len());
    for (template, per) in union {
        let mv = mover(ctx, p, &template);
        let base = |j: usize| -> St {
            match per[plan.spans[j].key] {
                Some(oi) => {
                    let b = &scenes[plan.spans[j].key][oi].blocks[0];
                    St { pos: b.pos, lin: db_to_lin(b.gain_db), size: b.size }
                }
                None => St { pos: template.first_pos(), lin: 0.0, size: 0.0 },
            }
        };
        let state = |j: usize, t: u64| -> St {
            let b = base(j);
            if plan.moves(j, &mv) { St { pos: plan.motion_pos(j, &mv, b.pos, t), ..b } } else { b }
        };
        let mut blocks: Vec<(u64, St, u64)> = vec![]; // (start, value, interp)
        let sample = |blocks: &mut Vec<(u64, St, u64)>, a: u64, b: u64, f: &dyn Fn(u64) -> St| {
            let mut t = a;
            let mut prev = blocks.last().map(|x| x.1.pos);
            while t < b {
                let e = (t + step).min(b);
                let mut v = f(e);
                if let Some(pp) = prev {
                    let max = SLEW * ((e - t) as f64 / plan.rate) as f32;
                    let d = ((v.pos.x - pp.x).powi(2) + (v.pos.y - pp.y).powi(2) + (v.pos.z - pp.z).powi(2)).sqrt();
                    if d > max {
                        v.pos = pp.lerp(v.pos, max / d);
                    }
                }
                prev = Some(v.pos);
                blocks.push((t, v, if blocks.is_empty() { 0 } else { e - t }));
                t = e;
            }
        };
        for j in 0..n {
            let s = &plan.spans[j];
            let next_ts = if j + 1 < n { plan.spans[j + 1].ts } else { len };
            let mov = plan.moves(j, &mv);
            if j == 0 {
                if mov {
                    sample(&mut blocks, 0, next_ts.max(1), &|t| state(0, t));
                } else {
                    blocks.push((0, state(0, 0), 0));
                }
                continue;
            }
            let prev_mov = plan.moves(j - 1, &mv);
            let (ts, te) = (s.ts.min(len), s.te.min(len));
            if !mov && !prev_mov {
                blocks.push((ts, state(j, te), te - ts));
            } else {
                let w = |t: u64| ((t.saturating_sub(ts)) as f32 / (te - ts).max(1) as f32).clamp(0.0, 1.0);
                sample(&mut blocks, ts, te, &|t| blend(state(j - 1, t), state(j, t), w(t)));
                if mov && te < next_ts {
                    sample(&mut blocks, te, next_ts, &|t| state(j, t));
                }
            }
        }
        // Merge repeats, then into object blocks.
        let mut merged: Vec<(u64, St, u64)> = vec![];
        for b in blocks {
            if let Some(last) = merged.last() {
                let same = (last.1.pos.x - b.1.pos.x).abs() < 1e-6
                    && (last.1.pos.y - b.1.pos.y).abs() < 1e-6
                    && (last.1.pos.z - b.1.pos.z).abs() < 1e-6
                    && (last.1.lin - b.1.lin).abs() < 1e-7
                    && (last.1.size - b.1.size).abs() < 1e-6;
                if same {
                    continue;
                }
                if b.0 <= last.0 {
                    merged.pop();
                }
            }
            merged.push(b);
        }
        let mut obj = template;
        obj.blocks = merged
            .iter()
            .enumerate()
            .map(|(i, (start, v, interp))| {
                let dur = merged.get(i + 1).map_or(u64::MAX, |nx| nx.0 - start);
                ObjectBlock {
                    start: *start,
                    dur,
                    pos: v.pos,
                    size: v.size,
                    gain_db: if v.lin <= 1e-7 { -240.0 } else { lin_to_db(v.lin) },
                    interp: if dur == u64::MAX { *interp } else { (*interp).min(dur) },
                }
            })
            .collect();
        if !obj.silent() {
            out.push(obj);
        }
    }
    // A linked pair whose partner was dropped as silent is no longer a pair.
    let mut count: HashMap<u32, usize> = HashMap::new();
    for o in &out {
        if let Some(l) = o.link {
            *count.entry(l).or_default() += 1;
        }
    }
    for o in &mut out {
        if o.link.is_some_and(|l| count[&l] != 2) {
            o.link = None;
        }
    }
    out
}
