//! Per-layer overrides (DESIGN §12 "Per-layer advanced panel"; the *Manual* preset). Keyed by
//! layer group: a stem ("vocals", "drums", "bass", "other", "guitar", "piano", "residual") or,
//! without stems, "direct" / "ambience" / "low" / "air" / "mirror". Saved with the project.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::geom::Vec3;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerOverride {
    /// Added to every object of the group.
    pub gain_db: f32,
    pub mute: bool,
    pub solo: bool,
    /// Place the group's direct sound here instead of where the engine would (x, y, z),
    /// spread ±width/2 along x.
    pub pos: Option<Vec3>,
    /// Stereo spread for `pos` (0 = point, 1 = ±1 in x).
    pub width: f32,
    /// 0..1 spread over the speaker layer.
    pub size: f32,
    /// Replaces *Stem anchor* for this group.
    pub anchor: Option<f32>,
    pub hpf_hz: Option<f32>,
    pub lpf_hz: Option<f32>,
    /// Extra decorrelation (0..1).
    pub decorrelate: f32,
    /// Extra delay (ms).
    pub delay_ms: f32,
}

impl LayerOverride {
    pub fn is_default(&self) -> bool {
        *self == LayerOverride::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Overrides(pub BTreeMap<String, LayerOverride>);

impl Overrides {
    pub fn get(&self, group: &str) -> Option<&LayerOverride> {
        self.0.get(group)
    }

    pub fn entry(&mut self, group: &str) -> &mut LayerOverride {
        self.0.entry(group.to_string()).or_default()
    }

    /// Drop groups whose override is all defaults.
    pub fn prune(&mut self) {
        self.0.retain(|_, v| !v.is_default());
    }

    pub fn any_solo(&self) -> bool {
        self.0.values().any(|o| o.solo)
    }

    pub fn is_empty(&self) -> bool {
        self.0.values().all(LayerOverride::is_default)
    }
}
