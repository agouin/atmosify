//! Accents (DESIGN §9.5): rules of the form *when* × *what* × *where* × *how*.
//!
//! - **Element accents** (Phase 2) fire on what the stems do: a stem going quiet or active, or a
//!   drum event such as a cymbal crash.
//! - **Section accents** (Phase 3, `when = { section = [...] }`) hold for the sections with those
//!   labels; **event accents** also fire on the analysis events (`drop`, `hit`, `stop`, …).
//!
//! The built-in set is `presets/accents.toml`; a project can carry its own list.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct When {
    /// Section label ids (`chorus`, `drop`, …).
    pub section: Option<Vec<String>>,
    /// An event kind: `crash` (drum stem), or an analysis event (`drop`, `hit`, `stop`, `vocal`, …).
    pub event: Option<String>,
    /// A stem whose activity triggers the accent…
    pub stem: Option<String>,
    /// …when it is active (`true`) or silent (`false`)…
    pub active: Option<bool>,
    /// …for at least this long (seconds).
    pub min_s: Option<f32>,
}

impl When {
    pub fn describe(&self) -> String {
        if let Some(s) = &self.section {
            return format!("section {}", s.join("/"));
        }
        if let Some(e) = &self.event {
            return format!("event: {e}");
        }
        if let Some(stem) = &self.stem {
            let state = if self.active.unwrap_or(true) { "active" } else { "silent" };
            let dur = self.min_s.map(|m| format!(" ≥ {m:.0} s")).unwrap_or_default();
            return format!("{stem} {state}{dur}");
        }
        "always".into()
    }

    /// Needs the structure analysis (sections).
    pub fn needs_sections(&self) -> bool {
        self.section.is_some()
    }

    /// Needs neural stems (stem activity, or the drum stem's crashes).
    pub fn needs_stems(&self) -> bool {
        self.stem.is_some() || self.event.as_deref() == Some("crash")
    }

    /// Does a section with this label id trigger it?
    pub fn matches_section(&self, label_id: &str) -> bool {
        self.section.as_ref().is_some_and(|v| v.iter().any(|l| crate::analysis::SectionLabel::parse(l).id() == label_id))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Accent {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub when: When,
    /// Layer group and part: `vocals.amb`, `drums.cym`, `other.pads`, `other.direct`, …
    pub layer: String,
    /// `heights` (the row covering the layer), `overhead`, `front_heights`, `surrounds`.
    pub to: String,
    /// `copy` or `move`; empty = the *Default accent mode* knob.
    #[serde(default)]
    pub mode: String,
    pub amount: f32,
    #[serde(default = "fade")]
    pub fade_s: f32,
    #[serde(default = "fade")]
    pub release_s: f32,
}

fn yes() -> bool {
    true
}
fn fade() -> f32 {
    0.5
}

#[derive(Deserialize)]
struct AccentFile {
    #[serde(default)]
    accent: Vec<Accent>,
}

pub const ACCENTS_TOML: &str = include_str!("../../../presets/accents.toml");

/// The built-in accent rules.
pub fn builtin() -> Vec<Accent> {
    toml::from_str::<AccentFile>(ACCENTS_TOML).expect("presets/accents.toml parses").accent
}

#[cfg(test)]
mod tests {
    #[test]
    fn builtin_accents_parse() {
        let a = super::builtin();
        assert!(a.iter().any(|x| x.when.event.as_deref() == Some("crash")));
        assert!(a.iter().any(|x| x.when.needs_sections()));
    }
}
