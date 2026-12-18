//! The Director (DESIGN §9.5): per-section knob deltas and motion, scaled by *Director depth*.
//! The rules are data (`presets/director.toml`); the engine turns them into scene automation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::analysis::{Section, SectionLabel};

/// How a section's state arrives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attack {
    /// Over *Transition length*, landing on the section's first downbeat.
    #[default]
    Glide,
    /// Gradually across the whole section (tension: pre-chorus, build, outro).
    Ramp,
    /// At the downbeat (drops).
    Hit,
}

/// The motion vocabulary (§9.5). Tempo-synced; pinned layers never move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionKind {
    Static,
    /// Every moving part wanders a little (±25° × Motion, 8-bar period, per-stem phase).
    Drift,
    /// The featured instrument swings around the room.
    Orbit,
    /// The featured instrument rises over the top toward the back and returns.
    FlyOver,
    /// Moving parts rise toward the heights (and widen) across the section.
    Lift,
    /// Moving parts open out and up on the first downbeat, then settle.
    Bloom,
}

impl MotionKind {
    pub const ALL: [MotionKind; 6] = [MotionKind::Static, MotionKind::Drift, MotionKind::Orbit, MotionKind::FlyOver, MotionKind::Lift, MotionKind::Bloom];

    pub fn id(self) -> &'static str {
        match self {
            MotionKind::Static => "static",
            MotionKind::Drift => "drift",
            MotionKind::Orbit => "orbit",
            MotionKind::FlyOver => "fly_over",
            MotionKind::Lift => "lift",
            MotionKind::Bloom => "bloom",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MotionKind::Static => "static",
            MotionKind::Drift => "drift",
            MotionKind::Orbit => "orbit",
            MotionKind::FlyOver => "fly-over",
            MotionKind::Lift => "lift",
            MotionKind::Bloom => "bloom",
        }
    }

    pub fn parse(s: &str) -> Option<MotionKind> {
        let k = s.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        MotionKind::ALL.into_iter().find(|m| m.id() == k)
    }

    /// The knob that enables this kind (`motion_drift`, …); `static` is always allowed.
    pub fn param_id(self) -> Option<&'static str> {
        match self {
            MotionKind::Static => None,
            MotionKind::Drift => Some("motion_drift"),
            MotionKind::Orbit => Some("motion_orbit"),
            MotionKind::FlyOver => Some("motion_fly_over"),
            MotionKind::Lift => Some("motion_lift"),
            MotionKind::Bloom => Some("motion_bloom"),
        }
    }

    /// Moves one featured instrument rather than every moving part.
    pub fn featured(self) -> bool {
        matches!(self, MotionKind::Orbit | MotionKind::FlyOver)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectorRule {
    pub intent: String,
    /// Knob id → value added at 100 % depth.
    pub delta: BTreeMap<String, f32>,
    /// Preferred motion types; the first enabled one is used.
    pub motion: Vec<String>,
    pub attack: Attack,
}

impl DirectorRule {
    /// The first motion kind of this rule allowed by `enabled` (None = static).
    pub fn motion_kind(&self, enabled: impl Fn(MotionKind) -> bool) -> Option<MotionKind> {
        self.motion.iter().filter_map(|m| MotionKind::parse(m)).find(|m| *m == MotionKind::Static || enabled(*m)).filter(|m| *m != MotionKind::Static)
    }
}

/// Rules per section label id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DirectorRules(pub BTreeMap<String, DirectorRule>);

pub const DIRECTOR_TOML: &str = include_str!("../../../presets/director.toml");

impl DirectorRules {
    pub fn builtin() -> DirectorRules {
        toml::from_str(DIRECTOR_TOML).expect("presets/director.toml parses")
    }

    pub fn for_label(&self, label: &SectionLabel) -> Option<&DirectorRule> {
        self.0.get(label.id())
    }

    /// The rule for one section with its timeline overrides applied (None = Director off).
    pub fn effective(&self, s: &Section) -> Option<DirectorRule> {
        if s.director.off {
            return None;
        }
        let mut r = self.for_label(&s.label).cloned().unwrap_or_default();
        for (k, v) in &s.director.delta {
            r.delta.insert(k.clone(), *v);
        }
        if let Some(m) = &s.director.motion {
            r.motion = vec![m.clone()];
        }
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_rules_cover_every_label_and_use_known_knobs() {
        let r = DirectorRules::builtin();
        for l in SectionLabel::all() {
            let rule = r.for_label(&l).unwrap_or_else(|| panic!("no rule for {}", l.id()));
            for k in rule.delta.keys() {
                assert!(crate::ParamSchema::get().def(k).is_some(), "{}: unknown knob {k}", l.id());
            }
            for m in &rule.motion {
                assert!(MotionKind::parse(m).is_some(), "{}: unknown motion {m}", l.id());
            }
        }
        assert_eq!(r.for_label(&SectionLabel::Drop).unwrap().attack, Attack::Hit);
        // Nothing in the default rules raises the ambience level (v0.11 feedback).
        assert!(r.0.values().all(|x| !x.delta.contains_key("ambience")));
    }

    #[test]
    fn overrides_replace_deltas_and_motion() {
        let r = DirectorRules::builtin();
        let mut s = Section::new(0.0, 10.0, SectionLabel::Chorus);
        s.director.delta.insert("height_level".into(), 0.0);
        s.director.motion = Some("orbit".into());
        let e = r.effective(&s).unwrap();
        assert_eq!(e.delta["height_level"], 0.0);
        assert_eq!(e.delta["immersion"], 0.3);
        assert_eq!(e.motion_kind(|_| true), Some(MotionKind::Orbit));
        assert_eq!(e.motion_kind(|m| m != MotionKind::Orbit), None);
        s.director.off = true;
        assert!(r.effective(&s).is_none());
        assert_eq!(MotionKind::parse("fly-over"), Some(MotionKind::FlyOver));
    }
}
