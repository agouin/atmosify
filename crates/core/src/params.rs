//! The parameter schema: every knob of the single parametric placement engine (DESIGN §12, §15.2).
//!
//! Defaults are the **Balanced** anchor. Presets are sparse value sets over these defaults.
//! Each knob records the roadmap phase in which it becomes audible (`phase`): phase-1 knobs
//! drive the DSP-only engine; phase-2 knobs need neural stems (audible once a separation model
//! is installed and the song's stems exist); phase-3 (sections) knobs need the structure
//! analysis (sections, beats), which every loaded song gets. The GUI shows that.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Num(f32),
    Choice(String),
}

impl Value {
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Value::Num(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_choice(&self) -> Option<&str> {
        match self {
            Value::Choice(v) => Some(v),
            _ => None,
        }
    }
}

/// The roadmap phase built so far: knobs with `phase` ≤ this can be audible.
pub const CURRENT_PHASE: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Group {
    Spatial,
    Stems,
    Mirror,
    Sections,
    Tone,
    Loudness,
}

impl Group {
    pub const ALL: [Group; 6] = [Group::Spatial, Group::Stems, Group::Mirror, Group::Sections, Group::Tone, Group::Loudness];
    pub fn label(self) -> &'static str {
        match self {
            Group::Spatial => "Spatial",
            Group::Stems => "Stems & separation",
            Group::Mirror => "Mirror & accents",
            Group::Sections => "Sections & motion (Director)",
            Group::Tone => "Tone & dynamics (remaster)",
            Group::Loudness => "Loudness & output",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Unit {
    /// Stored 0..1 (or 0..2), shown ×100 %.
    Percent,
    Db,
    Deg,
    Ms,
    Ratio,
    Beats,
    Lufs,
    Dbtp,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// `neg_inf_at_min`: the minimum means −∞ dB (mute).
    Num { min: f32, max: f32, step: f32, unit: Unit, neg_inf_at_min: bool },
    Choice(&'static [&'static str]),
    Bool,
}

/// How a knob moves along the Faithful ↔ Wow axis (§9.6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Interp {
    /// Piecewise-linear through the three anchors (dB knobs are linear in dB).
    Linear,
    /// Smoothstep-eased piecewise interpolation.
    Eased,
    /// Enums/bools: take the nearest anchor's value, switching at these t thresholds.
    Step { lo: f32, hi: f32 },
}

#[derive(Clone, Debug)]
pub struct ParamDef {
    pub id: &'static str,
    pub group: Group,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    /// The Balanced default.
    pub default: Value,
    pub interp: Interp,
    /// Hidden in the future Simple mode.
    pub advanced: bool,
    /// Roadmap phase in which this knob becomes audible (1 = now).
    pub phase: u8,
}

impl ParamDef {
    /// Clamp/validate a value for this knob. Returns `None` if the type doesn't match.
    pub fn sanitize(&self, v: &Value) -> Option<Value> {
        match (&self.kind, v) {
            (Kind::Num { min, max, .. }, Value::Num(x)) => Some(Value::Num(x.clamp(*min, *max))),
            (Kind::Num { min, max, .. }, Value::Bool(b)) => Some(Value::Num(if *b { *max } else { *min })),
            (Kind::Choice(opts), Value::Choice(c)) => {
                opts.iter().find(|o| o.eq_ignore_ascii_case(c)).map(|o| Value::Choice((*o).to_string()))
            }
            (Kind::Bool, Value::Bool(b)) => Some(Value::Bool(*b)),
            (Kind::Bool, Value::Num(x)) => Some(Value::Bool(*x != 0.0)),
            _ => None,
        }
    }

    /// Parse a CLI string (`0.6`, `60%`, `-3dB`, `focused`, `on`).
    pub fn parse(&self, s: &str) -> Option<Value> {
        let t = s.trim();
        match &self.kind {
            Kind::Num { unit, .. } => {
                let lower = t.to_ascii_lowercase();
                let (num, pct) = match lower.strip_suffix('%') {
                    Some(n) => (n.trim().to_string(), true),
                    None => (lower.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '°').trim().to_string(), false),
                };
                let mut x: f32 = if num == "-inf" { f32::NEG_INFINITY } else { num.parse().ok()? };
                if pct || (*unit == Unit::Percent && x > 2.0) {
                    x /= 100.0;
                }
                self.sanitize(&Value::Num(x))
            }
            Kind::Choice(_) => self.sanitize(&Value::Choice(t.to_string())),
            Kind::Bool => match t.to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "1" => Some(Value::Bool(true)),
                "off" | "false" | "no" | "0" => Some(Value::Bool(false)),
                _ => None,
            },
        }
    }

    pub fn format(&self, v: &Value) -> String {
        match (&self.kind, v) {
            (Kind::Num { unit, min, neg_inf_at_min, .. }, Value::Num(x)) => {
                if *neg_inf_at_min && *x <= *min {
                    return "−∞ dB".into();
                }
                match unit {
                    Unit::Percent => format!("{:.0}%", x * 100.0),
                    Unit::Db => format!("{x:+.1} dB"),
                    Unit::Deg => format!("{x:.0}°"),
                    Unit::Ms => format!("{x:.0} ms"),
                    Unit::Ratio => format!("{x:.2}"),
                    Unit::Beats => format!("{x:.0} beats"),
                    Unit::Lufs => format!("{x:.1} LUFS"),
                    Unit::Dbtp => format!("{x:.1} dBTP"),
                }
            }
            (_, Value::Choice(c)) => c.clone(),
            (_, Value::Bool(b)) => (if *b { "on" } else { "off" }).into(),
            (_, v) => format!("{v:?}"),
        }
    }
}

pub const CENTER_MODES: &[&str] = &["Phantom", "Subtle", "Focused", "Discrete"];
pub const SEPARATION_QUALITY: &[&str] = &["Draft", "High", "Max"];
pub const MIRROR_MODES: &[&str] = &["identical", "haas", "decorrelated", "ambience-only"];
pub const ACCENT_MODES: &[&str] = &["copy", "move"];
pub const LOUDNESS_TARGETS: &[&str] = &["Match source", "-18 LUFS", "-14 LUFS", "Custom"];
pub const LFE_MODES: &[&str] = &["Off", "Derived"];

const L: Interp = Interp::Linear;
const E: Interp = Interp::Eased;
const STEP: Interp = Interp::Step { lo: 0.25, hi: 0.75 };

fn num(min: f32, max: f32, step: f32, unit: Unit) -> Kind {
    Kind::Num { min, max, step, unit, neg_inf_at_min: false }
}
fn level(min: f32, max: f32) -> Kind {
    Kind::Num { min, max, step: 0.5, unit: Unit::Db, neg_inf_at_min: true }
}

#[allow(clippy::too_many_arguments)]
fn p(id: &'static str, group: Group, label: &'static str, kind: Kind, default: Value, interp: Interp, advanced: bool, phase: u8, help: &'static str) -> ParamDef {
    ParamDef { id, group, label, help, kind, default, interp, advanced, phase }
}

fn n(v: f32) -> Value {
    Value::Num(v)
}
fn c(v: &str) -> Value {
    Value::Choice(v.into())
}
fn b(v: bool) -> Value {
    Value::Bool(v)
}

pub struct ParamSchema {
    pub params: Vec<ParamDef>,
}

impl ParamSchema {
    pub fn get() -> &'static ParamSchema {
        &SCHEMA
    }

    pub fn def(&self, id: &str) -> Option<&ParamDef> {
        self.params.iter().find(|p| p.id == id)
    }

    pub fn defaults(&self) -> ParamValues {
        ParamValues(self.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect())
    }

    pub fn in_group(&self, g: Group) -> impl Iterator<Item = &ParamDef> {
        self.params.iter().filter(move |p| p.group == g)
    }
}

use Group::*;
use Unit::*;

static SCHEMA: LazyLock<ParamSchema> = LazyLock::new(|| ParamSchema {
    params: vec![
        // ── Spatial ───────────────────────────────────────────────────────────────
        p("immersion", Spatial, "Immersion", num(0.0, 1.0, 0.01, Percent), n(0.5), E, false, 1,
          "Master departure from the original stereo. 0% reproduces it exactly (sum-preserving)."),
        p("azimuth_warp", Spatial, "Azimuth warp", num(0.0, 1.0, 0.01, Ratio), n(0.25), L, true, 1,
          "How far the stereo stage wraps around you: ±30° maps to ±(30° + warp × 140°). Past the side walls the wrap is compressed into the rear corners (±135°), so hard-left and hard-right parts never meet behind you."),
        p("front_width", Spatial, "Front width", num(60.0, 120.0, 1.0, Deg), n(75.0), L, true, 1,
          "Spread of the front stage across L–C–R; above 60° it reaches past the fronts."),
        p("center", Spatial, "Center", Kind::Choice(CENTER_MODES), c("Subtle"), STEP, true, 1,
          "Phantom: nothing to C. Subtle: some center-panned content to C. Focused: all of it. Discrete: the whole vocal stem to C (with stems; otherwise acts as Focused)."),
        p("direct_elevation", Spatial, "Direct elevation", num(0.0, 0.5, 0.01, Ratio), n(0.05), L, true, 1,
          "Lifts the front stage toward front heights. On 5.1.2-RH it stays at ear level (heights are behind)."),
        p("surround_level", Spatial, "Surround level", level(-40.0, 6.0), n(-3.0), L, false, 1,
          "Level of everything sent to the surrounds."),
        p("height_level", Spatial, "Height level", level(-40.0, 6.0), n(-4.0), L, false, 1,
          "Level of everything sent to the heights."),
        p("height_air", Spatial, "Height air", num(0.0, 1.0, 0.01, Percent), n(0.3), L, true, 1,
          "Share of the > 8 kHz band of the front stage lifted toward the heights."),
        p("ambience", Spatial, "Ambience", num(0.0, 2.0, 0.01, Percent), n(1.1), L, false, 1,
          "Scales the extracted ambience."),
        p("ambience_height_share", Spatial, "Ambience → heights", num(0.0, 1.0, 0.01, Percent), n(0.4), L, true, 1,
          "Share of sent ambience that goes to the heights; the rest goes to the surrounds."),
        p("envelopment", Spatial, "Envelopment", num(0.0, 1.0, 0.01, Percent), n(0.5), L, true, 1,
          "Decorrelation of sent ambience (lower default: the WDST surrounds are already diffuse)."),
        p("precedence_ms", Spatial, "Precedence delay", num(0.0, 30.0, 0.5, Ms), n(12.0), L, true, 1,
          "Delay on surround/height sends so the front image stays anchored."),
        // ── Stems & separation (Phase 2) ──────────────────────────────────────────
        p("use_stems", Stems, "Use stems", Kind::Bool, b(true), STEP, true, 2,
          "Place neural stems (vocals, drums, bass, other) instead of the DSP-only layers, once the song is separated."),
        p("stem_anchor", Stems, "Stem anchor", num(0.0, 1.0, 0.01, Percent), n(0.4), L, true, 2,
          "Share (power) of each moved stem kept at its original position (anchor/spill, §8.5)."),
        p("stem_spread", Stems, "Stem spread", num(0.0, 1.0, 0.01, Percent), n(0.0), L, true, 2,
          "Keeps moved stems out of each other's way. 0%: every instrument stem wraps the same way, so a left-panned hi-hat and a left-panned synth land together. 100%: the drums stay a wide front kit and the other instruments take the sides and rear (their centre lifted toward the front heights)."),
        p("pin_vocals", Stems, "Pin lead vocal", Kind::Bool, b(true), STEP, true, 2,
          "Pinned layers never move: no warp, width or elevation (Center still routes them)."),
        p("pin_bass", Stems, "Pin bass", Kind::Bool, b(true), STEP, true, 2, "The bass stem stays on the front pair."),
        p("pin_kick", Stems, "Pin kick", Kind::Bool, b(true), STEP, true, 2, "The drums' center slice (kick click) stays put."),
        p("pin_snare", Stems, "Pin snare", Kind::Bool, b(true), STEP, true, 2, "The drums' center slice (snare) stays put."),
        p("lift_vocal_reverb", Stems, "Lift: vocal reverb → heights", num(0.0, 1.0, 0.01, Percent), n(0.4), L, true, 2,
          "Extra share of the vocal ambience that goes overhead instead of to the surrounds."),
        p("lift_cymbals", Stems, "Lift: cymbals → heights", num(0.0, 1.0, 0.01, Percent), n(0.3), L, true, 2,
          "Share of the drums' > 6 kHz band lifted to the heights covering the front stage."),
        p("lift_pads", Stems, "Lift: pads → heights", num(0.0, 1.0, 0.01, Percent), n(0.3), L, true, 2,
          "Share of the sustained, harmonic part of \"other\" (HPSS) lifted overhead."),
        p("separation_quality", Stems, "Separation quality", Kind::Choice(SEPARATION_QUALITY), c("High"), STEP, true, 2,
          "Draft: HTDemucs, one pass. High: the fine-tuned bag, 2 shifts. Max: the bag, 5 shifts, 50% overlap. Runs once per song and quality, then cached."),
        p("separation_character", Stems, "Separation character", num(0.0, 1.0, 0.01, Percent), n(0.5), L, true, 2,
          "0% Clean (the network's own stems) ↔ 100% Consistent (Wiener: stems re-derived from the mix). Re-decomposes the stems (a few seconds)."),
        // ── Mirror & accents ──────────────────────────────────────────────────────
        p("mirror_amount", Mirror, "Mirror amount", num(0.0, 1.0, 0.01, Percent), n(0.15), L, true, 1,
          "Front stage mirrored to the surrounds."),
        p("mirror_mode", Mirror, "Mirror mode", Kind::Choice(MIRROR_MODES), c("decorrelated"), STEP, true, 1,
          "identical combs off-center; haas adds 8–20 ms; decorrelated (default); ambience-only."),
        p("accents", Mirror, "Accents", Kind::Bool, b(true), Interp::Step { lo: 0.3, hi: 0.75 }, true, 2,
          "Accent rules (list below): section accents (chorus, drop…) and analysis events; with stems also element accents (stems going quiet/active, cymbal crashes)."),
        p("accent_mode", Mirror, "Default accent mode", Kind::Choice(ACCENT_MODES), c("copy"), STEP, true, 2,
          "copy: add the lifted copy on top; move: take it away from where it was."),
        // ── Sections & motion (Phase 3) ───────────────────────────────────────────
        p("director_depth", Sections, "Director depth", num(0.0, 1.0, 0.01, Percent), n(0.4), L, false, 3,
          "Scales the per-section deltas of presets/director.toml (chorus: more immersion and height, verse: less, …). 0 = a static mix. Edit a section on the timeline to override its deltas."),
        p("motion", Sections, "Motion", num(0.0, 1.0, 0.01, Percent), n(0.15), L, false, 3,
          "Depth of tempo-synced motion (drift, orbit, fly-over, lift, bloom), chosen per section by the Director. Pinned layers never move; scales with Immersion."),
        p("transition_beats", Sections, "Transition length", num(1.0, 16.0, 1.0, Beats), n(4.0), L, true, 3,
          "How long a section change glides; it lands on the section's first downbeat. Drops hit at the downbeat; pre-choruses, builds and outros ramp across the section."),
        p("motion_drift", Sections, "Motion: drift", Kind::Bool, b(true), STEP, true, 3,
          "Intro, breakdown, outro: moving parts wander a little (±25° × Motion, 8-bar period, each stem its own phase)."),
        p("motion_orbit", Sections, "Motion: orbit", Kind::Bool, b(true), STEP, true, 3,
          "Bridge (if fly-over is off): the featured instrument swings around the room."),
        p("motion_fly_over", Sections, "Motion: fly-over", Kind::Bool, b(true), STEP, true, 3,
          "Bridge: the featured instrument rises over the top toward the back and returns (8-bar period)."),
        p("motion_lift", Sections, "Motion: lift", Kind::Bool, b(true), STEP, true, 3,
          "Pre-chorus, build, solo: moving parts rise toward the heights and widen across the section."),
        p("motion_bloom", Sections, "Motion: bloom", Kind::Bool, b(true), STEP, true, 3,
          "Chorus, drop: moving parts open out and up on the first downbeat, then settle over two bars."),
        // ── Tone & dynamics (scene-bus remaster) ──────────────────────────────────
        p("tilt_db", Tone, "Tilt", num(-3.0, 3.0, 0.1, Db), n(0.0), L, true, 1, "Spectral tilt around 1 kHz."),
        p("bass_db", Tone, "Bass", num(-6.0, 6.0, 0.1, Db), n(0.0), L, true, 1, "Low shelf, 100 Hz."),
        p("presence_db", Tone, "Presence", num(-6.0, 6.0, 0.1, Db), n(0.0), L, true, 1, "Bell, 3 kHz."),
        p("air_db", Tone, "Air", num(-6.0, 6.0, 0.1, Db), n(0.0), L, true, 1, "High shelf, 10 kHz."),
        p("deesser", Tone, "De-esser on extracted vocals", Kind::Bool, b(true), STEP, true, 2,
          "Tames sibilance on vocal parts sent to the surrounds and heights (horn tweeters reveal it)."),
        p("punch", Tone, "Punch", num(0.0, 1.0, 0.01, Percent), n(0.0), L, true, 1, "Linked transient emphasis."),
        p("glue", Tone, "Glue", num(0.0, 1.0, 0.01, Percent), n(0.0), L, true, 1, "Gentle linked bus compression."),
        // ── Loudness & output ─────────────────────────────────────────────────────
        p("loudness_target", Loudness, "Loudness target", Kind::Choice(LOUDNESS_TARGETS), c("Match source"), STEP, false, 1,
          "Integrated loudness of the immersive render."),
        p("loudness_custom", Loudness, "Custom target", num(-30.0, -8.0, 0.5, Lufs), n(-16.0), L, true, 1, ""),
        p("true_peak", Loudness, "True-peak ceiling", num(-6.0, 0.0, 0.1, Dbtp), n(-1.0), L, true, 1, ""),
        p("lfe", Loudness, "LFE", Kind::Choice(LFE_MODES), c("Off"), Interp::Step { lo: 0.25, hi: 0.9 }, true, 1,
          "Off: the AVR bass-manages to the sub. Derived: low band → LFE."),
        p("lfe_level", Loudness, "LFE level", num(-20.0, 0.0, 0.5, Db), n(-6.0), L, true, 1, ""),
        p("preserve_dynamics", Loudness, "Preserve dynamics", Kind::Bool, b(true), STEP, true, 1,
          "Prefer turning down over limiting when the target needs more than the ceiling allows."),
    ],
});

/// A (possibly sparse) set of knob values keyed by param id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ParamValues(pub BTreeMap<String, Value>);

impl ParamValues {
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.0.get(id)
    }

    fn fallback(id: &str) -> Value {
        ParamSchema::get().def(id).map(|d| d.default.clone()).unwrap_or(Value::Num(0.0))
    }

    pub fn f(&self, id: &str) -> f32 {
        self.0.get(id).and_then(Value::as_f32).or_else(|| Self::fallback(id).as_f32()).unwrap_or(0.0)
    }

    pub fn b(&self, id: &str) -> bool {
        self.0.get(id).and_then(Value::as_bool).or_else(|| Self::fallback(id).as_bool()).unwrap_or(false)
    }

    pub fn choice(&self, id: &str) -> String {
        self.0
            .get(id)
            .and_then(|v| v.as_choice().map(str::to_string))
            .or_else(|| Self::fallback(id).as_choice().map(str::to_string))
            .unwrap_or_default()
    }

    pub fn set(&mut self, id: &str, v: Value) {
        self.0.insert(id.to_string(), v);
    }

    /// `self` layered over `base`: base's values, overridden by self's.
    pub fn over(&self, base: &ParamValues) -> ParamValues {
        let mut out = base.clone();
        for (k, v) in &self.0 {
            out.0.insert(k.clone(), v.clone());
        }
        out
    }

    /// Entries of `self` that differ from `base`.
    pub fn diff(&self, base: &ParamValues) -> ParamValues {
        ParamValues(self.0.iter().filter(|(k, v)| base.0.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    /// Drop unknown ids and clamp values to the schema. Returns warnings.
    pub fn sanitize(&mut self) -> Vec<String> {
        let schema = ParamSchema::get();
        let mut warn = vec![];
        let keys: Vec<String> = self.0.keys().cloned().collect();
        for k in keys {
            match schema.def(&k) {
                None => {
                    warn.push(format!("unknown parameter `{k}` ignored"));
                    self.0.remove(&k);
                }
                Some(d) => match d.sanitize(&self.0[&k]) {
                    Some(v) => {
                        self.0.insert(k, v);
                    }
                    None => {
                        warn.push(format!("bad value for `{k}` ignored"));
                        self.0.remove(&k);
                    }
                },
            }
        }
        warn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_defaults_are_valid() {
        let s = ParamSchema::get();
        for p in &s.params {
            assert_eq!(p.sanitize(&p.default).as_ref(), Some(&p.default), "{}", p.id);
        }
        let mut ids: Vec<_> = s.params.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), s.params.len(), "duplicate ids");
    }

    #[test]
    fn parse_cli_values() {
        let s = ParamSchema::get();
        assert_eq!(s.def("immersion").unwrap().parse("60%"), Some(Value::Num(0.6)));
        assert_eq!(s.def("immersion").unwrap().parse("0.6"), Some(Value::Num(0.6)));
        assert_eq!(s.def("height_level").unwrap().parse("-3dB"), Some(Value::Num(-3.0)));
        assert_eq!(s.def("center").unwrap().parse("focused"), Some(Value::Choice("Focused".into())));
        assert_eq!(s.def("preserve_dynamics").unwrap().parse("off"), Some(Value::Bool(false)));
    }
}
