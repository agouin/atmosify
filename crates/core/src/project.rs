//! Project file `Song.atmosify.toml` (DESIGN §15.5) and the provenance sidecar (§13).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::accents::Accent;
use crate::overrides::Overrides;
use crate::params::ParamValues;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportSettings {
    /// Layout ids plus `binaural` / `stereo`.
    pub targets: Vec<String>,
    /// `flac` (≤ 8 ch, else WAV automatically) or `wav`.
    pub format: String,
    /// 16, 24 or 32 (float).
    pub bits: u8,
    #[serde(default)]
    pub out_dir: Option<PathBuf>,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self { targets: vec!["5.1.2-rh".into(), "stereo".into()], format: "flac".into(), bits: 24, out_dir: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub input: PathBuf,
    /// blake3 of the input file.
    #[serde(default)]
    pub input_hash: String,
    pub preset: String,
    /// Edits over the preset (sparse).
    #[serde(default)]
    pub edits: ParamValues,
    #[serde(default)]
    pub room: Option<String>,
    #[serde(default)]
    pub export: ExportSettings,
    /// Per-layer overrides (Manual / per-layer panel).
    #[serde(default, skip_serializing_if = "Overrides::is_empty")]
    pub layers: Overrides,
    /// Accent rules; `None` = the built-in set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accents: Option<Vec<Accent>>,
}

impl Project {
    pub fn path_for(input: &Path) -> PathBuf {
        let stem = input.file_stem().unwrap_or_default().to_string_lossy();
        input.with_file_name(format!("{stem}.atmosify.toml"))
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let s = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, s)
    }

    pub fn load(path: &Path) -> std::io::Result<Project> {
        let s = std::fs::read_to_string(path)?;
        let mut p: Project = toml::from_str(&s).map_err(std::io::Error::other)?;
        p.edits.sanitize();
        Ok(p)
    }
}

/// `*.atmosify.json` next to every render: enough to reproduce it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Provenance {
    pub app: String,
    pub version: String,
    pub input: String,
    pub input_hash: String,
    pub preset: String,
    pub engine: String,
    pub params: ParamValues,
    pub layout: String,
    pub channel_order: Vec<String>,
    pub room: String,
    pub rate: u32,
    pub bits: u8,
    pub integrated_lufs: f32,
    pub true_peak_dbtp: f32,
    pub models: Vec<String>,
    /// Separation settings (model · shifts · overlap · character), when stems were used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separation: Option<String>,
    #[serde(default, skip_serializing_if = "Overrides::is_empty")]
    pub layers: Overrides,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Vec3;

    #[test]
    fn project_roundtrips_layers_and_accents() {
        let mut layers = Overrides::default();
        let v = layers.entry("vocals");
        v.gain_db = -2.5;
        v.pos = Some(Vec3::new(0.2, 0.8, 0.3));
        v.anchor = Some(0.25);
        let mut accents = crate::accents::builtin();
        accents[0].enabled = false;
        let p = Project {
            input: "song.flac".into(),
            input_hash: "abc".into(),
            preset: "stage".into(),
            edits: ParamValues::default(),
            room: None,
            export: ExportSettings::default(),
            layers,
            accents: Some(accents),
        };
        let s = toml::to_string_pretty(&p).unwrap();
        let back: Project = toml::from_str(&s).unwrap();
        assert_eq!(back, p);
        // Old project files (no layers/accents) still load.
        let old: Project = toml::from_str("input = \"a.flac\"\npreset = \"balanced\"\n").unwrap();
        assert!(old.layers.is_empty() && old.accents.is_none());
    }
}
