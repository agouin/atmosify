//! The scene model (DESIGN §10, D1): mono objects referencing decomposition layers, each with
//! position automation in ADM Cartesian space. Atmos-compatible semantics; ADM-mappable later.

use serde::{Deserialize, Serialize};

use crate::geom::Vec3;

/// What an object is, for the room view, meters and QC energy maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    /// Pinned low band (< ~120 Hz). Never moves.
    Low,
    /// Direct (coherent) sound, a pan-index slice of the stereo stage.
    Direct,
    /// The > 8 kHz part of a direct slice.
    Air,
    /// Extracted ambience.
    Ambience,
    /// Mirror copy of the front stage.
    Mirror,
    /// Derived LFE.
    Lfe,
    /// Classic Matrix reference engine.
    Matrix,
    /// The sustained, harmonic part of a stem's direct sound (HPSS): "pads" (Phase 2).
    Pad,
    /// What the separator didn't assign to any stem (mix − Σ stems). Stays at the front pair.
    Residual,
}

/// Which channel of which stereo layer feeds an object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayerRef {
    pub layer: String,
    /// 0 = left, 1 = right.
    pub channel: u8,
}

/// Per-object processing applied before panning.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectFx {
    #[serde(default)]
    pub hpf_hz: Option<f32>,
    #[serde(default)]
    pub lpf_hz: Option<f32>,
    #[serde(default)]
    pub delay_ms: f32,
    #[serde(default)]
    pub invert: bool,
    /// 0..1 mix of a velvet-noise decorrelated copy (above ~200 Hz).
    #[serde(default)]
    pub decorrelate: f32,
    #[serde(default)]
    pub decorr_seed: u32,
    /// Route only to the LFE channel (bypasses the panner).
    #[serde(default)]
    pub lfe_only: bool,
    /// 0..1 de-esser depth (extracted vocals sent around and above, §2.2: horn tweeters).
    #[serde(default)]
    pub deess: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjectBlock {
    /// Start sample.
    pub start: u64,
    /// Duration in samples (`u64::MAX` = to the end).
    pub dur: u64,
    pub pos: Vec3,
    /// 0..1 spread over the speaker layer.
    pub size: f32,
    pub gain_db: f32,
    /// Samples to glide into this block from the previous one.
    pub interp: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioObject {
    pub name: String,
    pub role: Role,
    pub source: LayerRef,
    pub blocks: Vec<ObjectBlock>,
    #[serde(default)]
    pub fx: ObjectFx,
    /// Objects sharing a link id are the two channels of one stereo layer. The renderer
    /// power-normalises them as they converge (two coherent copies at one point would be +3 dB).
    #[serde(default)]
    pub link: Option<u32>,
    /// Layer group for per-layer overrides, meters and colours: a stem name ("vocals", "drums",
    /// "bass", "other", …, "residual") or, without stems, "direct" / "ambience" / "low" / "air".
    #[serde(default)]
    pub group: String,
}

impl AudioObject {
    /// A static object: one block for the whole song.
    pub fn fixed(name: impl Into<String>, role: Role, layer: &str, channel: u8, pos: Vec3, gain_db: f32) -> Self {
        AudioObject {
            name: name.into(),
            role,
            source: LayerRef { layer: layer.into(), channel },
            blocks: vec![ObjectBlock { start: 0, dur: u64::MAX, pos, size: 0.0, gain_db, interp: 0 }],
            fx: ObjectFx::default(),
            link: None,
            group: String::new(),
        }
    }

    pub fn in_group(mut self, g: &str) -> Self {
        self.group = g.to_string();
        self
    }

    /// Silent for the whole song (every block at −∞).
    pub fn silent(&self) -> bool {
        self.blocks.iter().all(|b| b.gain_db <= -120.0)
    }

    pub fn with_fx(mut self, fx: ObjectFx) -> Self {
        self.fx = fx;
        self
    }

    pub fn linked(mut self, id: u32) -> Self {
        self.link = Some(id);
        self
    }

    /// Position at the start of the song (for the room view).
    pub fn first_pos(&self) -> Vec3 {
        self.blocks.first().map(|b| b.pos).unwrap_or_default()
    }

    pub fn first_gain_db(&self) -> f32 {
        self.blocks.first().map(|b| b.gain_db).unwrap_or(0.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub rate: u32,
    pub len: u64,
    pub objects: Vec<AudioObject>,
}

impl AudioObject {
    /// Index of the block playing at sample `t` (the last one starting at or before it).
    pub fn block_index_at(&self, t: u64) -> usize {
        self.blocks.partition_point(|b| b.start <= t).saturating_sub(1)
    }

    /// Position at sample `t`, following the glide into each block (for the room view).
    pub fn pos_at(&self, t: u64) -> Vec3 {
        let i = self.block_index_at(t);
        let Some(b) = self.blocks.get(i) else { return Vec3::default() };
        if i > 0 && b.interp > 0 && t < b.start + b.interp {
            let u = (t - b.start) as f32 / b.interp as f32;
            return self.blocks[i - 1].pos.lerp(b.pos, u);
        }
        b.pos
    }

    /// Gain (dB) at sample `t`, gliding linearly in amplitude like the renderer.
    pub fn gain_db_at(&self, t: u64) -> f32 {
        let i = self.block_index_at(t);
        let Some(b) = self.blocks.get(i) else { return -240.0 };
        if i > 0 && b.interp > 0 && t < b.start + b.interp {
            let u = (t - b.start) as f32 / b.interp as f32;
            let (a, z) = (crate::geom::db_to_lin(self.blocks[i - 1].gain_db), crate::geom::db_to_lin(b.gain_db));
            return crate::geom::lin_to_db(a + (z - a) * u);
        }
        b.gain_db
    }

    /// Does the object move (more than one distinct position)?
    pub fn moves(&self) -> bool {
        let p0 = self.first_pos();
        self.blocks.iter().any(|b| (b.pos.x - p0.x).abs() + (b.pos.y - p0.y).abs() + (b.pos.z - p0.z).abs() > 1e-4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_and_gain_follow_the_glides() {
        let mut o = AudioObject::fixed("x", Role::Direct, "d0", 0, Vec3::new(-1.0, 1.0, 0.0), 0.0);
        o.blocks[0].dur = 100;
        o.blocks.push(ObjectBlock { start: 100, dur: u64::MAX, pos: Vec3::new(1.0, 1.0, 0.0), size: 0.0, gain_db: -240.0, interp: 100 });
        assert_eq!(o.pos_at(50), Vec3::new(-1.0, 1.0, 0.0));
        assert!((o.pos_at(150).x - 0.0).abs() < 1e-6);
        assert_eq!(o.pos_at(500).x, 1.0);
        assert!((o.gain_db_at(150) - crate::geom::lin_to_db(0.5)).abs() < 1e-4);
        assert!(o.gain_db_at(300) < -200.0);
        assert!(o.moves());
    }
}
