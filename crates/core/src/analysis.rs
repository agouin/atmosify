//! Song analysis results (DESIGN §7.5): versioned, with confidences, editable in the GUI and
//! importable from external tools. Phase 1 fills only the loudness/source fields; beats,
//! sections and events arrive with the Phase 3 structure analysis.

use serde::{Deserialize, Serialize};

pub const ANALYSIS_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SectionLabel {
    Intro,
    Verse,
    PreChorus,
    Chorus,
    Bridge,
    Solo,
    Breakdown,
    Build,
    Drop,
    Outro,
    Other(String),
}

impl SectionLabel {
    pub fn name(&self) -> &str {
        match self {
            SectionLabel::Intro => "Intro",
            SectionLabel::Verse => "Verse",
            SectionLabel::PreChorus => "Pre-chorus",
            SectionLabel::Chorus => "Chorus",
            SectionLabel::Bridge => "Bridge",
            SectionLabel::Solo => "Solo",
            SectionLabel::Breakdown => "Breakdown",
            SectionLabel::Build => "Build",
            SectionLabel::Drop => "Drop",
            SectionLabel::Outro => "Outro",
            SectionLabel::Other(s) => s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub start_s: f64,
    pub end_s: f64,
    pub label: SectionLabel,
    /// Repetition cluster (A/B/C…).
    #[serde(default)]
    pub cluster: Option<char>,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub time_s: f64,
    pub kind: String,
    pub confidence: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub version: u32,
    pub duration_s: f64,
    #[serde(default)]
    pub integrated_lufs: Option<f32>,
    #[serde(default)]
    pub true_peak_dbtp: Option<f32>,
    #[serde(default)]
    pub tempo_bpm: Option<f32>,
    #[serde(default)]
    pub beats: Vec<f64>,
    #[serde(default)]
    pub downbeats: Vec<f64>,
    #[serde(default)]
    pub sections: Vec<Section>,
    #[serde(default)]
    pub events: Vec<Event>,
}
