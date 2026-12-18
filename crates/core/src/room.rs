//! Room profiles (DESIGN §2.2, §11, D13): real speaker positions, high-passes, trims and the
//! live-output configuration. Rendering for the live layout uses these instead of nominal
//! layout positions.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::layout::Layout;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomSpeaker {
    pub label: String,
    #[serde(default)]
    pub model: Option<String>,
    /// ADM Cartesian position `[x, y, z]`.
    #[serde(default)]
    pub pos: Option<[f32; 3]>,
    #[serde(default)]
    pub hpf_hz: Option<f32>,
    #[serde(default)]
    pub trim_db: f32,
    #[serde(default)]
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveOutput {
    /// `auto` (find the HDMI PCM whose ELD advertises 8-ch LPCM), or an ALSA hw name like `hw:1,7`.
    #[serde(default = "auto")]
    pub device: String,
    /// Preferred monitor name in the ELD when auto-detecting (the V6A passes the TV's: `S90H`).
    #[serde(default)]
    pub monitor_name: Option<String>,
    /// Layout sent live (must be HDMI-capable).
    pub layout: String,
}

fn auto() -> String {
    "auto".into()
}

impl Default for LiveOutput {
    fn default() -> Self {
        Self { device: auto(), monitor_name: None, layout: "5.1.2-rh".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The AVR's bass-management crossover ("Small" speakers). Heights are never cut above it.
    #[serde(default)]
    pub crossover_hz: Option<f32>,
    /// Default high-pass for height feeds.
    #[serde(default = "default_height_hpf")]
    pub height_hpf_hz: f32,
    #[serde(default)]
    pub live: LiveOutput,
    /// The layout a real-Atmos export (`atmos` target, DESIGN §13.3) is rendered to: the
    /// speakers the AVR actually lights from a bitstream. Default `5.1.4`.
    #[serde(default)]
    pub atmos_layout: Option<String>,
    #[serde(default)]
    pub speakers: Vec<RoomSpeaker>,
}

fn default_height_hpf() -> f32 {
    110.0
}

pub const LIVING_ROOM_TOML: &str = include_str!("../../../rooms/living-room-v6a.toml");

impl RoomProfile {
    pub fn living_room() -> RoomProfile {
        toml::from_str(LIVING_ROOM_TOML).expect("built-in room profile parses")
    }

    pub fn from_toml(s: &str) -> Result<RoomProfile, toml::de::Error> {
        toml::from_str(s)
    }

    pub fn load(path: &Path) -> anyhow_like::Result<RoomProfile> {
        let s = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&s)?)
    }

    /// A generic room for nominal positions (exports to standard layouts).
    pub fn nominal() -> RoomProfile {
        RoomProfile {
            id: "nominal".into(),
            name: "Nominal positions".into(),
            description: String::new(),
            crossover_hz: None,
            height_hpf_hz: default_height_hpf(),
            live: LiveOutput::default(),
            atmos_layout: None,
            speakers: vec![],
        }
    }

    /// Apply this room's positions, high-passes and trims to `layout` (by speaker label).
    /// Heights without an explicit high-pass get `height_hpf_hz`, never above the crossover.
    pub fn resolve(&self, layout: &Layout) -> Layout {
        let mut out = layout.clone();
        let mut hpf = self.height_hpf_hz;
        if let Some(x) = self.crossover_hz {
            hpf = hpf.min(x);
        }
        for s in &mut out.speakers {
            if let Some(r) = self.speakers.iter().find(|r| r.label == s.label) {
                if let Some(p) = r.pos {
                    s.pos = p.into();
                }
                s.hpf_hz = r.hpf_hz.or(s.hpf_hz);
                s.trim_db = r.trim_db;
            }
            if s.is_height() && s.hpf_hz.is_none() {
                s.hpf_hz = Some(hpf);
            }
        }
        out
    }

    /// The real-Atmos feed layout (unresolved; rendering resolves it against the room).
    pub fn atmos_layout(&self) -> Layout {
        self.atmos_layout.as_deref().and_then(Layout::builtin).unwrap_or_else(|| Layout::builtin("5.1.4").unwrap())
    }

    pub fn live_layout(&self) -> Layout {
        let l = Layout::builtin(&self.live.layout).unwrap_or_else(|| Layout::builtin("5.1.2-rh").unwrap());
        self.resolve(&l)
    }
}

/// Tiny local error alias so `core` doesn't need anyhow.
pub mod anyhow_like {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn living_room_parses_and_resolves() {
        let r = RoomProfile::living_room();
        let l = r.live_layout();
        assert_eq!(l.id, "5.1.2-rh");
        let lrh = &l.speakers[l.index_of("Lrh").unwrap()];
        assert!(lrh.hpf_hz.is_some());
        assert!(lrh.pos.y < -0.9);
        // Atmos bitstreams light the front heights on the V6A.
        assert_eq!(r.atmos_layout().id, "5.1.2-fh");
        assert_eq!(RoomProfile::nominal().atmos_layout().id, "5.1.4");
    }
}
